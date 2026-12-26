//! Register scans of Modbus devices on a node's bus (`plc_nodes.modbus_scan`): enbygg asks the
//! node for one raw read at a time (`bus_read`, signed like any command), and the shared
//! [`enbygg_modbus::scan::Scan`] decides what to read next. Each result is kept, so the next scan
//! of the same device and table also says which registers changed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use enbygg_core::service::{SupportsResponse, handler};
use enbygg_core::{Hass, ServiceError};
use enbygg_modbus::profile::TableName;
use enbygg_modbus::scan::{self, Refusal, Scan};
use serde_json::{Map, Value as Json, json};
use tokio::sync::oneshot;

use crate::{PLATFORM, Shared};

/// How long one read may take, the network both ways included.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The default range: where most devices keep their registers.
const DEFAULT_LAST: u16 = 1999;
const DEFAULT_BLOCK: u16 = 50;

#[derive(Default)]
pub(crate) struct Scans {
    next_id: u32,
    /// Read id → who waits for its answer.
    waiting: BTreeMap<u32, (String, oneshot::Sender<Json>)>,
    /// Nodes with a scan running: one at a time per bus.
    busy: BTreeSet<String>,
    /// `device/table` → the registers the last scan found.
    last: BTreeMap<String, BTreeMap<u16, u16>>,
}

impl Scans {
    /// A node's answer to a raw read.
    pub(crate) fn answer(&mut self, node: &str, answer: Json) {
        let Some(id) = answer["id"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            return;
        };
        if self.waiting.get(&id).is_some_and(|(n, _)| n == node)
            && let Some((_, tx)) = self.waiting.remove(&id)
        {
            let _ = tx.send(answer);
        }
    }
}

/// Frees the node when a scan ends, however it ends.
struct Busy {
    shared: Shared,
    node: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.shared.lock().scans.busy.remove(&self.node);
    }
}

pub(crate) fn register(hass: &Hass, shared: &Shared) {
    let s = shared.clone();
    hass.register_service(
        PLATFORM,
        "modbus_scan",
        json!({
            "name": "Scan Modbus registers",
            "description": "Read a range of a Modbus device's registers through its node, to find \
                            the ones nobody documented. Only reads. Run it again after changing \
                            something on the device to see which registers changed.",
            "fields": {
                "device": {"description": "The device's name from [[plc_nodes.modbus]]", "required": true},
                "table": {"description": "holding (default), input, coil or discrete"},
                "first": {"description": "First address (default 0)"},
                "last": {"description": "Last address (default 1999)"},
                "unit": {"description": "Another unit address on the same bus, instead of the device's"},
            }
        }),
        SupportsResponse::Only,
        handler(move |call| {
            let s = s.clone();
            async move { run(&s, &call.data).await.map(Some).map_err(ServiceError::Failed) }
        }),
    );
}

/// Claim `node`'s bus for a scan; it is freed when the guard is dropped.
pub(crate) fn claim(shared: &Shared, node: &str, name: &str) -> Result<impl Drop, String> {
    if !shared.lock().scans.busy.insert(node.to_string()) {
        return Err(format!("a scan is already running on {name}'s bus"));
    }
    Ok(Busy {
        shared: shared.clone(),
        node: node.to_string(),
    })
}

/// One raw read through `node` (`read` holds unit, table, address, count and maybe serial
/// settings): the node's answer, or `None` if it did not answer in time.
pub(crate) async fn raw_read(
    shared: &Shared,
    node: &str,
    mut read: Json,
) -> Result<Option<Json>, String> {
    let (id, rx) = {
        let mut g = shared.lock();
        g.scans.next_id = g.scans.next_id.wrapping_add(1);
        let id = g.scans.next_id;
        let (tx, rx) = oneshot::channel();
        g.scans.waiting.insert(id, (node.to_string(), tx));
        read["cmd"] = json!("bus_read");
        read["id"] = json!(id);
        if let Err(e) = g.command(node, read) {
            g.scans.waiting.remove(&id);
            return Err(e);
        }
        (id, rx)
    };
    match tokio::time::timeout(READ_TIMEOUT, rx).await {
        Ok(Ok(a)) => Ok(Some(a)),
        _ => {
            shared.lock().scans.waiting.remove(&id);
            Ok(None)
        }
    }
}

pub(crate) fn number(data: &Map<String, Json>, key: &str, default: u16) -> Result<u16, String> {
    match data.get(key) {
        None | Some(Json::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| format!("{key} must be a number 0–65535")),
    }
}

async fn run(shared: &Shared, data: &Map<String, Json>) -> Result<Json, String> {
    let device = data["device"]
        .as_str()
        .ok_or("device is required: the name of a [[plc_nodes.modbus]] device")?;
    let table = match data.get("table") {
        None | Some(Json::Null) => TableName::Holding,
        Some(t) => serde_json::from_value::<TableName>(t.clone())
            .map_err(|_| "table must be holding, input, coil or discrete")?,
    };
    let first = number(data, "first", 0)?;
    let last = number(data, "last", DEFAULT_LAST)?;
    let mut scan = Scan::new(table.table(), first, last, DEFAULT_BLOCK)?;

    let (node, key, name, unit, node_name) = {
        let g = shared.lock();
        let dev = g
            .buses
            .iter()
            .find(|d| d.cfg.name.eq_ignore_ascii_case(device) || d.cfg.key == device)
            .ok_or_else(|| {
                let known: Vec<&str> = g.buses.iter().map(|d| d.cfg.name.as_str()).collect();
                if known.is_empty() {
                    "no Modbus devices are set up: add one under [[plc_nodes.modbus]]".to_string()
                } else {
                    format!(
                        "no Modbus device called `{device}`; there are {}",
                        known.join(", ")
                    )
                }
            })?;
        let (node_name, key, name, unit) = (
            dev.cfg.node.clone(),
            dev.cfg.key.clone(),
            dev.cfg.name.clone(),
            dev.cfg.unit,
        );
        let unit = match data.get("unit") {
            None | Some(Json::Null) => unit,
            Some(_) => u8::try_from(number(data, "unit", 0)?)
                .ok()
                .filter(|u| (1..=247).contains(u))
                .ok_or("unit must be 1–247")?,
        };
        let node = g.find(&node_name)?;
        (node, key, name, unit, node_name)
    };
    let _busy = claim(shared, &node, &node_name)?;
    tracing::info!(
        "plc nodes: scanning {name} (unit {unit}) {} {first}–{last}",
        scan::table_name(table.table())
    );

    let started = Instant::now();
    while let Some((address, count)) = scan.next() {
        let read = json!({
            "unit": unit, "table": table, "address": address, "count": count,
        });
        let Some(answer) = raw_read(shared, &node, read).await? else {
            return Err(format!(
                "{name}'s node stopped answering during the scan (after {} reads)",
                scan.requests()
            ));
        };
        if answer["ok"] == true {
            let values: Vec<u16> = answer["values"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u16::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();
            scan.answered(&values);
        } else if answer.get("exception").is_some() {
            scan.refused(Refusal::Exception);
        } else if answer["error"] == "no answer" {
            scan.refused(Refusal::Silence);
        } else {
            // The node refused the read itself: no point in going on.
            return Err(format!(
                "{}: {}",
                name,
                answer["error"]
                    .as_str()
                    .unwrap_or("the node refused the read")
            ));
        }
    }

    let report = scan.report();
    let slot = format!("{key}/{}", scan::table_name(table.table()));
    let mut out = serde_json::to_value(&report).map_err(|e| e.to_string())?;
    out["device"] = json!(name);
    out["unit"] = json!(unit);
    out["seconds"] = json!((started.elapsed().as_secs_f64() * 10.0).round() / 10.0);
    if report.failed.is_none() {
        let mut g = shared.lock();
        if let Some(before) = g.scans.last.get(&slot) {
            out["changed"] = json!(scan::compare(before, scan.values()));
        }
        g.scans.last.insert(slot, scan.values().clone());
    }
    tracing::info!(
        "plc nodes: scan of {name} found {} registers in {} reads",
        report.found,
        report.requests
    );
    Ok(out)
}
