//! Exploring a device over Modbus TCP, for `modbus.find` and `modbus.scan`.
//!
//! - **Find** tries each unit address with a read of one holding register. A unit is there when
//!   it answers with anything: a value or a refusal (an exception). A gateway that reports its
//!   target failed, and silence, both mean nobody is at that address.
//! - **Scan** reads a range of one table through the shared [`Scan`], which splits the blocks a
//!   device refuses until each register is tried on its own.
//!
//! Both send one read at a time, taking turns with the polling, and only read.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use enbygg_modbus::pdu::Response;
use enbygg_modbus::profile::TableName;
use enbygg_modbus::scan::{Refusal, Scan};
use enbygg_modbus::{Error as MbError, Exception, Table};
use serde_json::{Map, Value as Json, json};

use crate::{NO_ANSWER, Req};

const DEFAULT_LAST_UNIT: u16 = 247;
const DEFAULT_LAST: u16 = 1999;
const DEFAULT_BLOCK: u16 = 50;
/// The longest a find may take if no unit answers, polling in between included: below the 30
/// minutes the host waits for a reply.
const MAX_FIND_MS: u64 = 25 * 60_000;
/// However it goes, a find or scan answers within this long, with what it found so far: the
/// host waits 30 minutes for a reply, and a call it gave up on would block the next one.
pub(crate) const DEADLINE_MS: i64 = 25 * 60_000;
/// The most registers one scan reads. A device that refuses every block costs about 1.2 reads
/// per register (the block, its pieces, then each register), so 10 000 registers is about 12 000
/// reads: 20 minutes at 100 ms a read on a slow RS-485 gateway.
const MAX_SCAN: u32 = 10_000;

enum Kind {
    Find {
        next: u16,
        last: u16,
        address: u16,
        found: Vec<Json>,
        tries: u32,
        /// Tries the gateway answered for with "the target did not respond".
        gateway_said: u32,
        timeout_ms: u64,
    },
    Scan {
        unit: u8,
        first: u16,
        last: u16,
        scan: Scan,
    },
}

pub(crate) struct Survey {
    call: u32,
    started_ms: i64,
    kind: Kind,
    /// Stopped at the deadline, with where to go on from.
    stopped: Option<String>,
}

impl Survey {
    /// A search of unit addresses `first..=last` (default 1–247).
    /// `polling`: the device has registers polled in between, which may time out as well.
    pub(crate) fn find(
        call: u32,
        data: &Json,
        timeout_ms: u64,
        polling: bool,
        now_ms: i64,
    ) -> Result<Self, String> {
        let first = number(data, "first", 1)?;
        let last = number(data, "last", DEFAULT_LAST_UNIT)?;
        if !(1..=247).contains(&first) || !(1..=247).contains(&last) {
            return Err("unit addresses are 1–247".into());
        }
        if last < first {
            return Err(format!("last ({last}) is before first ({first})"));
        }
        // With polling, each try may wait behind a poll read that times out too.
        let per_try_ms = timeout_ms * if polling { 2 } else { 1 };
        let worst_ms = u64::from(last - first + 1) * per_try_ms;
        if worst_ms > MAX_FIND_MS {
            let fit = (MAX_FIND_MS / per_try_ms.max(1)).max(1);
            return Err(format!(
                "trying units {first}–{last} could take {} minutes if none answers \
                 ({per_try_ms} ms each, polling included), more than a call may wait: try up to \
                 {fit} units at a time with `first` and `last`",
                worst_ms.div_ceil(60_000)
            ));
        }
        Ok(Self {
            call,
            started_ms: now_ms,
            stopped: None,
            kind: Kind::Find {
                next: first,
                last,
                address: number(data, "address", 0)?,
                found: Vec::new(),
                tries: 0,
                gateway_said: 0,
                timeout_ms,
            },
        })
    }

    /// A register scan of the configured unit, or of `unit` if given.
    pub(crate) fn scan(call: u32, data: &Json, unit: u8, now_ms: i64) -> Result<Self, String> {
        let table = match data.get("table") {
            None | Some(Json::Null) => TableName::Holding,
            Some(t) => serde_json::from_value::<TableName>(t.clone())
                .map_err(|_| "table must be holding, input, coil or discrete")?,
        };
        let unit = match data.get("unit") {
            None | Some(Json::Null) => unit,
            Some(_) => u8::try_from(number(data, "unit", 0)?)
                .ok()
                .filter(|u| (1..=247).contains(u))
                .ok_or("unit must be 1–247")?,
        };
        let first = number(data, "first", 0)?;
        let last = number(data, "last", DEFAULT_LAST)?;
        if last >= first && u32::from(last - first) + 1 > MAX_SCAN {
            return Err(format!(
                "{first}–{last} is {} registers; a scan reads at most {MAX_SCAN} at a time, so \
                 the call can finish: split it with `first` and `last`",
                u32::from(last - first) + 1
            ));
        }
        Ok(Self {
            call,
            started_ms: now_ms,
            stopped: None,
            kind: Kind::Scan {
                unit,
                first,
                last,
                scan: Scan::new(table.table(), first, last, DEFAULT_BLOCK)?,
            },
        })
    }

    pub(crate) fn call(&self) -> u32 {
        self.call
    }

    pub(crate) fn what(&self) -> &'static str {
        match self.kind {
            Kind::Find { .. } => "search for units",
            Kind::Scan { .. } => "register scan",
        }
    }

    /// The next read: the unit to send it to, and the request.
    pub(crate) fn next(&self) -> Option<(u8, Req)> {
        if self.stopped.is_some() {
            return None;
        }
        match &self.kind {
            Kind::Find {
                next,
                last,
                address,
                ..
            } => (next <= last).then(|| {
                // `next` is 1–247 while it is at most `last`.
                let unit = u8::try_from(*next).unwrap_or(1);
                let read = Req::Read {
                    table: Table::Holding,
                    address: *address,
                    count: 1,
                };
                (unit, read)
            }),
            Kind::Scan { unit, scan, .. } => scan.next().map(|(address, count)| {
                let read = Req::Read {
                    table: scan.table(),
                    address,
                    count,
                };
                (*unit, read)
            }),
        }
    }

    /// What came back for the read [`Survey::next`] gave.
    pub(crate) fn heard(&mut self, result: Result<Response<'_>, MbError>) {
        match &mut self.kind {
            Kind::Find {
                next,
                found,
                tries,
                gateway_said,
                ..
            } => {
                *tries += 1;
                let unit = *next;
                *next += 1;
                match result {
                    Ok(Response::Registers(w)) => {
                        found.push(json!({"unit": unit, "value": w.get(0).unwrap_or(0)}))
                    }
                    Ok(_) => found.push(json!({"unit": unit})),
                    Err(MbError::Exception(x)) if gateway_silence(x) => *gateway_said += 1,
                    Err(MbError::Exception(Exception(NO_ANSWER))) => {}
                    Err(MbError::Exception(x)) => {
                        found.push(json!({"unit": unit, "refused": x.describe()}))
                    }
                    // An answer that doesn't parse still came from someone.
                    Err(e) => found.push(json!({"unit": unit, "refused": e.to_string()})),
                }
            }
            Kind::Scan { scan, .. } => {
                let count = scan.next().map_or(0, |(_, c)| usize::from(c));
                match result {
                    Ok(Response::Registers(w)) => {
                        let values: Vec<u16> = (0..count).filter_map(|i| w.get(i)).collect();
                        scan.answered(&values);
                    }
                    Ok(Response::Bits(b)) => {
                        let values: Vec<u16> =
                            (0..count).filter_map(|i| b.get(i)).map(u16::from).collect();
                        scan.answered(&values);
                    }
                    Ok(Response::Written) => scan.refused(Refusal::Exception),
                    Err(MbError::Exception(x)) if gateway_silence(x) || x.0 == NO_ANSWER => {
                        scan.refused(Refusal::Silence)
                    }
                    Err(_) => scan.refused(Refusal::Exception),
                }
            }
        }
    }

    /// Stop at the deadline, noting where a next call can go on from.
    pub(crate) fn expire(&mut self, now_ms: i64) {
        if self.stopped.is_some() || now_ms - self.started_ms < DEADLINE_MS {
            return;
        }
        let Some((unit, Req::Read { address, .. })) = self.next() else {
            return;
        };
        let minutes = DEADLINE_MS / 60_000;
        self.stopped = Some(match self.kind {
            Kind::Find { .. } => format!(
                "stopped after {minutes} minutes, before unit {unit}: go on with `first: {unit}`"
            ),
            Kind::Scan { .. } => format!(
                "stopped after {minutes} minutes, at address {address}: go on with \
                 `first: {address}`"
            ),
        });
    }

    pub(crate) fn is_done(&self) -> bool {
        self.next().is_none()
    }

    /// For a finished scan: `unit/table`, under which its values are kept, the range it read,
    /// and the values.
    pub(crate) fn scanned(&self) -> Option<(String, RangeInclusive<u16>, &BTreeMap<u16, u16>)> {
        match &self.kind {
            Kind::Scan {
                unit,
                first,
                last,
                scan,
            } if scan.failed().is_none() && self.stopped.is_none() => Some((
                format!("{unit}/{}", enbygg_modbus::scan::table_name(scan.table())),
                *first..=*last,
                scan.values(),
            )),
            _ => None,
        }
    }

    /// The answer for the caller.
    pub(crate) fn report(&self, device: &str, now_ms: i64) -> Result<Json, String> {
        let seconds = ((now_ms - self.started_ms) as f64 / 100.0).round() / 10.0;
        match &self.kind {
            Kind::Find {
                found,
                tries,
                gateway_said,
                timeout_ms,
                ..
            } => {
                let mut out = json!({
                    "device": device, "found": found, "tries": tries, "seconds": seconds,
                });
                let hint = if *tries > 1 && found.len() == *tries as usize {
                    Some(
                        "every unit address answered: this is likely a Modbus TCP device that \
                         ignores the unit address, not a gateway. Any unit works (often 1 or 255)"
                            .to_string(),
                    )
                } else if found.is_empty() && *gateway_said > 0 {
                    Some(
                        "the gateway is there, but nothing behind it answered: check the RS-485 \
                         wiring (A to A, B to B; if that fails, swap them) and that the gateway's \
                         speed and parity match the device's"
                            .to_string(),
                    )
                } else if found.is_empty() {
                    Some(format!(
                        "nothing answered within {timeout_ms} ms: is the address a Modbus TCP \
                         device or gateway? A slow device may need a longer `timeout_ms`"
                    ))
                } else {
                    None
                };
                if let Some(h) = self.stopped.clone().or(hint) {
                    out["hint"] = json!(h);
                }
                Ok(out)
            }
            Kind::Scan { unit, scan, .. } => {
                let mut out = serde_json::to_value(scan.report()).map_err(|e| e.to_string())?;
                out["device"] = json!(device);
                out["unit"] = json!(unit);
                out["seconds"] = json!(seconds);
                if let Some(why) = &self.stopped {
                    out["failed"] = json!(why);
                }
                Ok(out)
            }
        }
    }
}

/// The gateway answered for a unit that did not.
fn gateway_silence(x: Exception) -> bool {
    x == Exception::GATEWAY_TARGET_FAILED || x == Exception::GATEWAY_PATH_UNAVAILABLE
}

fn number(data: &Json, key: &str, default: u16) -> Result<u16, String> {
    let empty = Map::new();
    let data = data.as_object().unwrap_or(&empty);
    match data.get(key) {
        None | Some(Json::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| format!("{key} must be a number 0–65535")),
    }
}
