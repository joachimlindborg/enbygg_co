//! Modbus TCP devices, described by profiles.
//!
//! Reads a device's registers on a schedule and turns them into entities: numbers become
//! sensors, registers with named values become text sensors (or selects, when writable), bits
//! become binary sensors and writable coils become switches. RS-485 (Modbus RTU) devices are
//! reached through a Modbus TCP gateway: a cheap serial-to-Ethernet adapter, or an ESP32.
//!
//! ```toml
//! [[plugin]]
//! use = "modbus"
//! host = "192.168.1.70"       # the device, or the RS-485 gateway
//! # port = 502
//! # unit = 1                  # the Modbus unit address behind the gateway
//! profile = "systemair-residential"
//! # name = "Ventilation"      # device name (default: the profile's model)
//! # room = "Pannrum"
//! # poll = 10                 # seconds between reads
//! # read_only = true          # never write, whatever the profile allows
//! # offset = 0                # override how the manual numbers registers
//!
//! # Without a profile, or on top of one: the same fields as a profile's registers.
//! # [[plugin.register]]
//! # key = "flow_temperature"
//! # name = "Flow temperature"
//! # register = 40008
//! # type = "i16"
//! # scale = 0.1
//! # unit = "°C"
//! ```
//!
//! Exploring a device: `modbus.find` tries each unit address behind a gateway, and
//! `modbus.scan` reads a range of registers to find the ones nobody documented (see
//! [`survey`]). A `host` with no profile and no registers is enough for both.
//!
//! Reads are sent one at a time (an RS-485 bus has one master, and gateways mix up parallel
//! requests). A failing read makes only its own entities unavailable, with one log line; three
//! unanswered requests in a row reconnect. Writes go before the next read and are read back.

pub use enbygg_modbus::profile;

mod survey;

use std::collections::{BTreeSet, VecDeque};

use enbygg_modbus::{Error as MbError, Exception, Request, Response, Table, tcp};
use enbygg_plugin::entity::{self, DeviceDesc, EntityDesc, StateClass};
use enbygg_plugin::{Command, Ctx, Event, Manifest, Plugin, config_str};
use serde_json::Value as Json;

use profile::{Block, Profile, Reading, RegisterDef, Resolved, Shape};

const CONN: u32 = 1;
const T_POLL: u32 = 1;
const T_TIMEOUT: u32 = 2;
const T_RECONNECT: u32 = 3;
/// A find or scan has run as long as it may.
const T_DEADLINE: u32 = 4;
/// The model register is read again this long after a first answer, while the entities wait.
const T_IDENTIFY: u32 = 5;
const IDENTIFY_AGAIN_MS: u64 = 3_000;
const DEFAULT_POLL_MS: u64 = 10_000;
const DEFAULT_TIMEOUT_MS: u64 = 2_000;
const MAX_BACKOFF_MS: u64 = 60_000;
/// Unanswered requests in a row before the connection is assumed dead.
const MAX_SILENT: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Req {
    Read {
        table: Table,
        address: u16,
        count: u16,
    },
    WriteRegister {
        address: u16,
        value: u16,
    },
    WriteCoil {
        address: u16,
        on: bool,
    },
}

impl Req {
    fn request(self) -> Request<'static> {
        match self {
            Req::Read {
                table,
                address,
                count,
            } => Request::Read {
                table,
                address,
                count,
            },
            Req::WriteRegister { address, value } => Request::WriteRegister { address, value },
            Req::WriteCoil { address, on } => Request::WriteCoil { address, on },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Job {
    Identify,
    Version(usize),
    Block(usize),
    Write {
        key: String,
        req: Req,
        shown: Json,
    },
    /// A read for the find or scan answering `call`, to `unit`.
    Survey {
        unit: u8,
        call: u32,
    },
}

struct Pending {
    transaction: u16,
    job: Job,
    req: Req,
}

#[derive(Default)]
pub struct Modbus {
    host: String,
    port: u16,
    unit: u8,
    poll_ms: u64,
    timeout_ms: u64,
    read_only: bool,
    allow_persistent: bool,
    offset: i32,
    profile: Option<Profile>,
    registers: Vec<RegisterDef>,
    blocks: Vec<Block>,
    /// The checked registers, before the model is known: some apply only to some models.
    resolved: Option<Resolved>,
    device_name: Option<String>,
    room: Option<String>,
    model: Option<String>,
    version: Vec<u16>,
    added: bool,
    /// The model register has given its answer (named or not), so it isn't read again.
    model_done: bool,
    /// The registers only some models have are in use: the model is known.
    models_applied: bool,
    /// A failed read of the model register was logged (once; it is retried, less and less often).
    model_warned: bool,
    /// The model register's last answer: a model counts once it reads the same twice in a row,
    /// a few seconds apart (a poll cycle apart once the entities are there), so a unit that
    /// answers zeros for a while at start isn't taken for another model.
    model_seen: Option<u16>,
    /// Answers of the model register that haven't settled yet, while the entities wait.
    model_reads: u8,
    /// Failed reads of the model register in a row, and the cycle it is read again at.
    model_fails: u32,
    model_retry: u64,
    /// The name the entities were added with, kept when the model is learned later.
    entity_name: Option<String>,
    connected: bool,
    stopped: bool,
    buf: Vec<u8>,
    transaction: u16,
    pending: Option<Pending>,
    queue: VecDeque<Job>,
    /// Blocks whose last read failed, so each failure is logged once.
    failing: BTreeSet<usize>,
    /// Registers that showed a value their profile doesn't name (logged once).
    odd_values: BTreeSet<usize>,
    silent: u32,
    /// The unit behind the gateway doesn't answer at all (logged once, not per read).
    unit_down: bool,
    backoff_ms: u64,
    cycles: u64,
    /// The poll timer is set: the cycle finished and the next one waits.
    poll_armed: bool,
    /// No profile and no registers: there only to be explored with find and scan.
    explore_only: bool,
    /// A find or scan in progress (one at a time).
    survey: Option<survey::Survey>,
    /// Whether the survey sends next, so polling goes on during a scan.
    survey_turn: bool,
    /// `unit/table` → what earlier scans of it read, for `changed`.
    scanned: std::collections::BTreeMap<String, Scanned>,
}

/// What earlier scans of one table read: the values that answered, and every range they
/// covered, answered or not. `changed` compares only where an earlier scan looked.
#[derive(Default)]
struct Scanned {
    values: std::collections::BTreeMap<u16, u16>,
    /// Ranges read so far, sorted and merged.
    covered: Vec<std::ops::RangeInclusive<u16>>,
}

impl Scanned {
    fn covers(&self, address: u16) -> bool {
        self.covered.iter().any(|r| r.contains(&address))
    }

    fn cover(&mut self, range: std::ops::RangeInclusive<u16>) {
        self.covered.push(range);
        self.covered.sort_by_key(|r| *r.start());
        let mut merged: Vec<std::ops::RangeInclusive<u16>> = Vec::new();
        for r in self.covered.drain(..) {
            match merged.last_mut() {
                Some(last) if u32::from(*r.start()) <= u32::from(*last.end()) + 1 => {
                    if r.end() > last.end() {
                        *last = *last.start()..=*r.end();
                    }
                }
                _ => merged.push(r),
            }
        }
        self.covered = merged;
    }
}

impl Plugin for Modbus {
    fn manifest() -> Manifest {
        Manifest::new("modbus", "Modbus", env!("CARGO_PKG_VERSION"))
            .description("Modbus TCP devices and RS-485 devices behind a Modbus TCP gateway")
            .network("{host}:{port}")
            .network("{host}:502")
            .domains(&["sensor", "binary_sensor", "select", "switch"])
            .config("host", true, "the device's or gateway's address")
            .config("port", false, "its TCP port (default 502)")
            .config("unit", false, "the Modbus unit address (default 1)")
            .config(
                "profile",
                false,
                "a built-in device profile, e.g. systemair-residential",
            )
            .config("register", false, "registers to read, like a profile's")
            .config("name", false, "the device's name")
            .config("room", false, "the room it is in")
            .config("poll", false, "seconds between reads (default 10)")
            .config(
                "timeout_ms",
                false,
                "how long to wait for an answer (default 2000)",
            )
            .config("offset", false, "protocol address = register + offset")
            .config("read_only", false, "never write to the device")
            .config(
                "allow_persistent_writes",
                false,
                "allow writes the device saves to its EEPROM",
            )
            .service(
                "find",
                "Try each unit address behind the gateway to see which answer. Reads one \
                 register per try.",
                &[
                    ("first", false, "first unit address (default 1)"),
                    ("last", false, "last unit address (default 247)"),
                    ("address", false, "the holding register to read (default 0)"),
                ],
            )
            .service(
                "scan",
                "Read a range of the device's registers, to find the ones nobody documented. \
                 Only reads. Run it again after changing something on the device to see which \
                 registers changed.",
                &[
                    ("table", false, "holding (default), input, coil or discrete"),
                    ("first", false, "first address (default 0)"),
                    ("last", false, "last address (default 1999)"),
                    (
                        "unit",
                        false,
                        "another unit address behind the same gateway",
                    ),
                ],
            )
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if self.stopped {
            return;
        }
        match event {
            Event::Start { config, .. } => {
                if let Err(e) = self.configure(&config) {
                    self.stopped = true;
                    ctx.fail(e);
                    return;
                }
                if self.explore_only {
                    ctx.info(format!(
                        "nothing to read yet: set `profile` (one of: {}) or list \
                         `[[plugin.register]]`s. Meanwhile modbus.find and modbus.scan explore \
                         the device",
                        profile::builtin_names()
                    ));
                }
                self.backoff_ms = 1_000;
                ctx.connect(CONN, &self.host, self.port, None);
            }
            Event::Connected { .. } => {
                self.connected = true;
                self.silent = 0;
                self.buf.clear();
                self.pending = None;
                self.queue.clear();
                ctx.info(format!(
                    "connected to {}:{}, unit {}",
                    self.host, self.port, self.unit
                ));
                if self.added {
                    self.resume_model(ctx);
                    self.start_cycle();
                } else if self.identify().is_some() {
                    self.queue.push_back(Job::Identify);
                } else {
                    self.add_entities(ctx);
                    self.queue_cycle();
                }
                self.pump(ctx);
            }
            Event::Received { data, .. } => {
                self.buf.extend_from_slice(&data);
                self.drain(ctx);
            }
            Event::Closed { error, .. } => {
                let why = error.map_or("closed by the device".to_string(), |e| e.message);
                self.lost(ctx, &why);
            }
            Event::Timer { id: T_RECONNECT } => {
                ctx.connect(CONN, &self.host, self.port, None);
            }
            Event::Timer { id: T_POLL } => {
                self.poll_armed = false;
                if self.connected {
                    self.start_cycle();
                    self.pump(ctx);
                }
            }
            Event::Timer { id: T_TIMEOUT } => self.timed_out(ctx),
            Event::Timer { id: T_IDENTIFY } => {
                if self.connected && !self.added && !self.queue.contains(&Job::Identify) {
                    self.queue.push_front(Job::Identify);
                    self.pump(ctx);
                }
            }
            Event::Timer { id: T_DEADLINE } => {
                if let Some(s) = self.survey.as_mut() {
                    s.stop();
                }
                self.finish_survey(ctx);
                self.pump(ctx);
            }
            Event::Command { entity, command } => self.command(&entity, &command, ctx),
            Event::Call {
                call,
                service,
                data,
            } => self.call(call, &service, &data, ctx),
            _ => {}
        }
    }
}

impl Modbus {
    fn configure(&mut self, config: &Json) -> Result<(), String> {
        let host = config_str(config, "host")
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .ok_or("set `host` to the address of the device or its Modbus TCP gateway")?;
        self.host = host;
        self.port =
            number(config, "port", 1, 65_535)?.unwrap_or(u64::from(tcp::DEFAULT_PORT)) as u16;
        self.unit = number(config, "unit", 0, 255)?.unwrap_or(1) as u8;
        self.poll_ms = number(config, "poll", 1, 86_400)?.map_or(DEFAULT_POLL_MS, |s| s * 1_000);
        self.timeout_ms = number(config, "timeout_ms", 100, 60_000)?.unwrap_or(DEFAULT_TIMEOUT_MS);
        self.read_only = flag(config, "read_only")?;
        self.allow_persistent = flag(config, "allow_persistent_writes")?;
        self.device_name = config_str(config, "name").filter(|s| !s.trim().is_empty());
        self.room = config_str(config, "room").filter(|s| !s.trim().is_empty());

        let mut extra = Vec::new();
        if let Some(name) = config_str(config, "profile") {
            let text = profile::builtin(&name).ok_or_else(|| {
                format!(
                    "no built-in profile `{name}`; the profiles are: {}",
                    profile::builtin_names()
                )
            })?;
            let p = profile::parse(text).map_err(|e| format!("profile `{name}`: {e}"))?;
            self.profile = Some(p);
        }
        if let Some(list) = config.get("register") {
            // A register with a profile's key replaces the profile's; duplicates within the
            // config are left for `validate` to report.
            extra = serde_json::from_value(list.clone()).map_err(|e| format!("`register`: {e}"))?;
        }
        let offset = match config.get("offset") {
            Some(o) => Some(
                o.as_i64()
                    .and_then(|o| i32::try_from(o).ok())
                    .filter(|o| (-1_000..=1_000).contains(o))
                    .ok_or(format!("`offset` must be a small whole number, not {o}"))?,
            ),
            None => None,
        };
        if self.profile.is_none() && extra.is_empty() {
            self.explore_only = true;
            self.offset = offset.unwrap_or(0);
            return Ok(());
        }
        let resolved = Resolved::new(self.profile.as_ref(), extra, offset, self.allow_persistent)?;
        self.offset = resolved.offset;
        self.use_registers(&resolved.for_model(None));
        self.resolved = Some(resolved);
        Ok(())
    }

    fn use_registers(&mut self, r: &Resolved) {
        self.blocks = r.plan();
        self.registers = r.registers.clone();
    }

    fn identify(&self) -> Option<&profile::Identify> {
        self.profile.as_ref()?.identify.as_ref()
    }

    fn address(&self, register: u16) -> Option<u16> {
        u16::try_from(i64::from(register) + i64::from(self.offset)).ok()
    }

    /// A poll cycle; while the model register hasn't answered, it is read first (after failed
    /// reads, every 2nd, 4th … 32nd cycle, so a register that never answers costs little).
    fn start_cycle(&mut self) {
        if self.added
            && !self.model_done
            && self.cycles >= self.model_retry
            && self.identify().is_some()
            && !self.queue.contains(&Job::Identify)
        {
            self.queue.push_back(Job::Identify);
        }
        self.queue_cycle();
    }

    fn queue_cycle(&mut self) {
        for i in 0..self.blocks.len() {
            if !self.queue.contains(&Job::Block(i)) {
                self.queue.push_back(Job::Block(i));
            }
        }
    }

    /// Send the next job if nothing is waiting for an answer. A find or scan takes turns with
    /// the polling.
    fn pump(&mut self, ctx: &mut Ctx) {
        while self.pending.is_none() && self.connected {
            // The cycle is done once the queue runs dry, whether a survey read goes next or not.
            if self.queue.is_empty() && self.added && !self.poll_armed {
                self.cycles += 1;
                self.poll_armed = true;
                ctx.timer(T_POLL, self.poll_ms);
            }
            if let Some(s) = self.survey.as_ref()
                && let Some((unit, req)) = s.next()
                && (self.survey_turn || self.queue.is_empty())
            {
                let call = s.call();
                self.survey_turn = false;
                self.send_to(unit, Job::Survey { unit, call }, req, ctx);
                return;
            }
            self.survey_turn = self.survey.is_some();
            let Some(job) = self.queue.pop_front() else {
                self.finish_survey(ctx);
                return;
            };
            let req = match &job {
                Job::Identify => {
                    let Some((id, address)) = self
                        .identify()
                        .map(|i| (i.table, i.register))
                        .and_then(|(t, r)| Some((t, self.address(r)?)))
                    else {
                        continue;
                    };
                    Req::Read {
                        table: id.table(),
                        address,
                        count: 1,
                    }
                }
                Job::Version(i) => {
                    let Some(address) = self
                        .identify()
                        .and_then(|id| id.version.get(*i).copied())
                        .and_then(|r| self.address(r))
                    else {
                        continue;
                    };
                    Req::Read {
                        table: Table::Holding,
                        address,
                        count: 1,
                    }
                }
                Job::Block(i) => {
                    let Some(b) = self.blocks.get(*i) else {
                        continue;
                    };
                    Req::Read {
                        table: b.table,
                        address: b.address,
                        count: b.count,
                    }
                }
                Job::Write { req, .. } => *req,
                Job::Survey { .. } => continue,
            };
            self.send(job, req, ctx);
        }
    }

    fn send(&mut self, job: Job, req: Req, ctx: &mut Ctx) {
        self.send_to(self.unit, job, req, ctx);
    }

    fn send_to(&mut self, unit: u8, job: Job, req: Req, ctx: &mut Ctx) {
        self.transaction = self.transaction.wrapping_add(1);
        let mut frame = [0u8; tcp::MAX_FRAME];
        match tcp::encode_request(self.transaction, unit, &req.request(), &mut frame) {
            Ok(n) => {
                ctx.send(CONN, frame[..n].to_vec());
                ctx.timer(T_TIMEOUT, self.timeout_ms);
                self.pending = Some(Pending {
                    transaction: self.transaction,
                    job,
                    req,
                });
            }
            Err(e) => ctx.warn(format!("could not encode a request: {e}")),
        }
    }

    fn drain(&mut self, ctx: &mut Ctx) {
        loop {
            let n = match tcp::frame_len(&self.buf) {
                None => return,
                Some(Err(e)) => {
                    ctx.warn(format!(
                        "the device sent something that isn't Modbus TCP ({e})"
                    ));
                    ctx.close(CONN);
                    self.lost(ctx, "not Modbus TCP");
                    return;
                }
                Some(Ok(n)) if self.buf.len() < n => return,
                Some(Ok(n)) => n,
            };
            let frame: Vec<u8> = self.buf.drain(..n).collect();
            let Ok(f) = tcp::parse(&frame) else { continue };
            let Some(p) = self.pending.take_if(|p| p.transaction == f.transaction) else {
                // A late answer to a request that already timed out.
                continue;
            };
            ctx.cancel_timer(T_TIMEOUT);
            self.silent = 0;
            let result = enbygg_modbus::pdu::parse_response(&p.req.request(), f.pdu);
            self.answered(p.job, result, ctx);
            self.pump(ctx);
        }
    }

    fn answered(&mut self, job: Job, result: Result<Response<'_>, MbError>, ctx: &mut Ctx) {
        match job {
            Job::Survey { call, .. } => {
                // A read of a survey that already answered (stopped at its deadline) is not the
                // next survey's.
                if let Some(s) = self.survey.as_mut().filter(|s| s.call() == call) {
                    s.heard(result);
                }
                self.finish_survey(ctx);
            }
            Job::Identify => {
                let id = self.identify().cloned();
                let mut versions = false;
                match (result, id) {
                    (Ok(Response::Registers(w)), Some(_))
                        if self.model_seen != Some(w.get(0).unwrap_or(0)) =>
                    {
                        // A first or changed answer: read it again before trusting it, a few
                        // seconds later while the entities wait for it (up to four times),
                        // else at the next cycle.
                        self.model_seen = Some(w.get(0).unwrap_or(0));
                        self.model_fails = 0;
                        self.model_reads = self.model_reads.saturating_add(1);
                        if !self.added && self.model_reads < 4 {
                            ctx.timer(T_IDENTIFY, IDENTIFY_AGAIN_MS);
                            return;
                        }
                    }
                    (Ok(Response::Registers(w)), Some(id)) => {
                        // The same answer twice, named or not, is final: only a failed or
                        // changing read is tried again.
                        self.model_done = true;
                        let v = w.get(0).unwrap_or(0);
                        match id.values.get(&v.to_string()) {
                            Some(model) => {
                                self.model = Some(model.clone());
                                ctx.info(format!("the device says it is a {model}"));
                            }
                            None if !id.values.is_empty() => ctx.warn(format!(
                                "the model register says {v}, which the profile doesn't know: \
                                 is this the right profile, and the right `offset`? Registers \
                                 only some models have stay out"
                            )),
                            None => {}
                        }
                        if self.version.is_empty() {
                            for i in 0..id.version.len() {
                                self.queue.push_back(Job::Version(i));
                                versions = true;
                            }
                        }
                    }
                    (Err(e), _) => {
                        // Logged once. A unit that answers nothing at all is reported by the
                        // block reads; this read alone doesn't mark it down.
                        self.model_fails = self.model_fails.saturating_add(1);
                        self.model_retry = self.cycles + (1u64 << self.model_fails.min(5));
                        if !self.model_warned {
                            self.model_warned = true;
                            ctx.warn(format!(
                                "could not read the model register: {}; it is tried again now \
                                 and then, and registers only some models have wait for it",
                                explain(&e)
                            ));
                        }
                    }
                    _ => self.model_done = true,
                }
                if !versions {
                    self.identified(ctx);
                }
            }
            Job::Version(i) => {
                if let Ok(Response::Registers(w)) = result {
                    self.version.push(w.get(0).unwrap_or(0));
                }
                let last = self.identify().map_or(0, |id| id.version.len());
                if i + 1 >= last {
                    self.identified(ctx);
                }
            }
            Job::Block(i) => match result {
                Ok(r) => {
                    if self.unit_down {
                        self.unit_down = false;
                        ctx.info(format!("unit {} answers again", self.unit));
                    }
                    if self.failing.remove(&i) {
                        ctx.info(format!("{} reads again", self.describe_block(i)));
                    }
                    self.publish_block(i, &r, ctx);
                }
                Err(e) => {
                    if unit_silent(&e) {
                        self.unit_silent(&e, ctx);
                        self.failing.insert(i);
                    } else if self.failing.insert(i) {
                        ctx.warn(format!("{}: {}", self.describe_block(i), explain(&e)));
                    }
                    let members = self
                        .blocks
                        .get(i)
                        .map(|b| b.members.clone())
                        .unwrap_or_default();
                    for m in members {
                        if let Some(r) = self.registers.get(m) {
                            ctx.unavailable(&r.key);
                        }
                    }
                }
            },
            Job::Write { key, shown, .. } => match result {
                Ok(_) => {
                    ctx.info(format!("wrote {key} = {shown}"));
                    // Read it back first, so the entity shows what the device took.
                    if let Some(b) = self.block_of(&key)
                        && !self.queue.contains(&Job::Block(b))
                    {
                        self.queue.push_front(Job::Block(b));
                    }
                }
                Err(e) => ctx.warn(format!("could not write {key} = {shown}: {}", explain(&e))),
            },
        }
    }

    fn describe_block(&self, i: usize) -> String {
        let Some(b) = self.blocks.get(i) else {
            return "a read".into();
        };
        let names: Vec<&str> = b
            .members
            .iter()
            .filter_map(|m| self.registers.get(*m).map(|r| r.key.as_str()))
            .take(3)
            .collect();
        let more = if b.members.len() > 3 { ", …" } else { "" };
        format!(
            "reading {} {}–{} ({}{more})",
            table_name(b.table),
            b.address,
            u32::from(b.address) + u32::from(b.count) - 1,
            names.join(", ")
        )
    }

    fn block_of(&self, key: &str) -> Option<usize> {
        let idx = self.registers.iter().position(|r| r.key == key)?;
        self.blocks.iter().position(|b| b.members.contains(&idx))
    }

    fn publish_block(&mut self, i: usize, r: &Response<'_>, ctx: &mut Ctx) {
        let Some(b) = self.blocks.get(i).cloned() else {
            return;
        };
        for &m in &b.members {
            let Some(def) = self.registers.get(m) else {
                continue;
            };
            let Some(address) = self.address(def.register) else {
                continue;
            };
            match profile::reading(def, address, &b, r) {
                Some(Reading::On(on)) => ctx.set_on(&def.key, Some(on)),
                Some(Reading::Number(v)) => ctx.set_number(&def.key, Some(v)),
                Some(Reading::Raw(raw)) => {
                    let key = raw.to_string();
                    let text = match def.values.get(&key) {
                        Some(t) => t.clone(),
                        None => {
                            if self.odd_values.insert(m) {
                                ctx.warn(format!(
                                    "{} is {key}, which the profile doesn't name",
                                    def.key
                                ));
                            }
                            key
                        }
                    };
                    ctx.set_text(&def.key, Some(text));
                }
                None => {}
            }
        }
    }

    /// After a reconnect: the model was settled but the version reads (and so `identified`)
    /// were cut off by the lost connection. Read the versions again, or apply the model.
    fn resume_model(&mut self, ctx: &mut Ctx) {
        if !self.model_done || self.models_applied {
            return;
        }
        let versions = self.identify().map_or(0, |id| id.version.len());
        if self.version.len() < versions {
            self.version.clear();
            for i in 0..versions {
                self.queue.push_back(Job::Version(i));
            }
        } else if self.model.is_some() {
            self.apply_model(ctx);
        }
    }

    /// The model register answered (or failed): add the entities the first time, and the
    /// registers only this model has once the model is known.
    fn identified(&mut self, ctx: &mut Ctx) {
        if !self.added {
            self.add_entities(ctx);
            self.queue_cycle();
        } else if self.model.is_some() && !self.models_applied {
            self.apply_model(ctx);
        }
    }

    /// The device's name, and its description for its entities.
    fn device(&self) -> (String, DeviceDesc) {
        let p = self.profile.as_ref();
        let name = self
            .device_name
            .clone()
            .or_else(|| {
                let maker = p.and_then(|p| p.manufacturer.clone());
                let model = self
                    .model
                    .clone()
                    .or_else(|| p.and_then(|p| p.model.clone()));
                match (maker, model) {
                    (Some(a), Some(b)) => Some(format!("{a} {b}")),
                    (a, b) => a.or(b),
                }
            })
            .unwrap_or_else(|| format!("Modbus {}", self.host));
        let mut device = DeviceDesc::new(&format!("unit-{}", self.unit), &name);
        if let Some(m) = p.and_then(|p| p.manufacturer.as_deref()) {
            device = device.manufacturer(m);
        }
        if let Some(m) = self.model.as_deref().or(p.and_then(|p| p.model.as_deref())) {
            device = device.model(m);
        }
        if !self.version.is_empty() {
            let v: Vec<String> = self.version.iter().map(u16::to_string).collect();
            device = device.sw_version(&v.join("."));
        }
        if let Some(r) = &self.room {
            device = device.room(r);
        }
        (name, device)
    }

    fn add_register(&self, def: &RegisterDef, name: &str, device: &DeviceDesc, ctx: &mut Ctx) {
        // "Ventilation" + "Fan level" → "Ventilation fan level": ids and rules stay clear
        // with several devices.
        let mut def = def.clone();
        def.name = format!("{name} {}", lower_first(&def.name));
        ctx.add_entity(entity_for(&def, device));
    }

    /// Whether some registers apply only to some models.
    fn has_model_registers(&self) -> bool {
        self.resolved
            .as_ref()
            .is_some_and(|r| r.registers.iter().any(|d| !d.models.is_empty()))
    }

    /// Remove the entities of registers this model doesn't have, from earlier runs too. Done
    /// only once the model is known: an unknown model removes nothing.
    fn remove_other_models(&self, ctx: &mut Ctx) {
        let Some(model) = self.model.as_deref() else {
            return;
        };
        let Some(r) = &self.resolved else {
            return;
        };
        for def in r.registers.iter().filter(|d| !d.fits(Some(model))) {
            ctx.remove_entity(&def.key);
        }
    }

    fn add_entities(&mut self, ctx: &mut Ctx) {
        if self.added {
            return;
        }
        self.added = true;
        // If the model is known, add the registers only it has.
        if let Some(r) = self
            .resolved
            .as_ref()
            .map(|r| r.for_model(self.model.as_deref()))
        {
            self.use_registers(&r);
        }
        self.models_applied = self.model.is_some();
        // Removed first, so a new entity can take the id an old one had.
        self.remove_other_models(ctx);
        let (name, device) = self.device();
        self.entity_name = Some(name.clone());
        for def in &self.registers {
            self.add_register(def, &name, &device, ctx);
        }
        // All there, unless registers for a model not yet known are still to come.
        if self.models_applied || !self.has_model_registers() {
            ctx.entities_done();
        }
        if self.explore_only {
            return;
        }
        ctx.info(format!(
            "{name}: {} entities in {} reads every {} s",
            self.registers.len(),
            self.blocks.len(),
            self.poll_ms / 1_000
        ));
    }

    /// The model became known after the entities were added: poll the registers only it has,
    /// add their entities and remove those of other models.
    fn apply_model(&mut self, ctx: &mut Ctx) {
        let Some(r) = self
            .resolved
            .as_ref()
            .map(|r| r.for_model(self.model.as_deref()))
        else {
            return;
        };
        self.models_applied = true;
        let before: BTreeSet<String> = self.registers.iter().map(|d| d.key.clone()).collect();
        self.use_registers(&r);
        // Block and register numbers changed: start the cycle again with the new plan.
        self.queue.retain(|j| !matches!(j, Job::Block(_)));
        self.failing.clear();
        self.odd_values.clear();
        self.queue_cycle();
        self.remove_other_models(ctx);
        // The entities already there keep their names: the new ones are named the same way.
        let (fresh, device) = self.device();
        let name = self.entity_name.clone().unwrap_or(fresh);
        let new: Vec<RegisterDef> = self
            .registers
            .iter()
            .filter(|d| !before.contains(&d.key))
            .cloned()
            .collect();
        for def in &new {
            self.add_register(def, &name, &device, ctx);
        }
        ctx.entities_done();
        ctx.info(format!(
            "{name}: {} more entities for the {}",
            new.len(),
            self.model.as_deref().unwrap_or("model")
        ));
    }

    fn command(&mut self, key: &str, command: &Command, ctx: &mut Ctx) {
        let Some(def) = self.registers.iter().find(|r| r.key == key).cloned() else {
            return;
        };
        if self.read_only {
            ctx.warn(format!("{key}: not written, the plugin is `read_only`"));
            return;
        }
        if !def.writable {
            ctx.warn(format!("{key}: the profile does not allow writing it"));
            return;
        }
        let Some(address) = self.address(def.register) else {
            return;
        };
        let (req, shown) = match (def.shape(), command) {
            (Shape::Select, Command::SelectOption { option }) => {
                let Some((value, _)) = def.options().into_iter().find(|(_, o)| o == option) else {
                    ctx.warn(format!("{key}: `{option}` is not one of its options"));
                    return;
                };
                let Ok(value) =
                    u16::try_from(value).or_else(|_| i16::try_from(value).map(|v| v as u16))
                else {
                    ctx.warn(format!("{key}: {value} does not fit a 16-bit register"));
                    return;
                };
                (
                    Req::WriteRegister { address, value },
                    Json::String(option.clone()),
                )
            }
            (Shape::Switch, Command::TurnOn { .. }) => (
                Req::WriteCoil {
                    address,
                    on: !def.invert,
                },
                Json::Bool(true),
            ),
            (Shape::Switch, Command::TurnOff { .. }) => (
                Req::WriteCoil {
                    address,
                    on: def.invert,
                },
                Json::Bool(false),
            ),
            _ => {
                ctx.warn(format!("{key}: that command doesn't fit this entity"));
                return;
            }
        };
        if !self.connected {
            ctx.warn(format!("{key}: not connected to the device; not written"));
            return;
        }
        self.queue
            .retain(|j| !matches!(j, Job::Write { key: k, .. } if k == key));
        self.queue.push_front(Job::Write {
            key: key.to_string(),
            req,
            shown,
        });
        self.pump(ctx);
    }

    /// `modbus.find` and `modbus.scan`.
    fn call(&mut self, call: u32, service: &str, data: &Json, ctx: &mut Ctx) {
        let started = match service {
            _ if self.survey.is_some() => Err(format!(
                "a {} is already running on {}",
                self.survey.as_ref().map_or("scan", survey::Survey::what),
                self.label()
            )),
            _ if !self.connected => Err(format!(
                "not connected to {}:{}; check that it is on and reachable",
                self.host, self.port
            )),
            "find" => survey::Survey::find(
                call,
                data,
                self.timeout_ms,
                !self.blocks.is_empty(),
                ctx.now_ms(),
            ),
            "scan" => survey::Survey::scan(call, data, self.unit, ctx.now_ms()),
            other => Err(format!("no service `{other}`")),
        };
        match started {
            Ok(s) => {
                ctx.info(format!("{}: starting a {}", self.label(), s.what()));
                self.survey = Some(s);
                self.survey_turn = true;
                // A timer, not the clock: it can't be fooled by the clock being set.
                ctx.timer(T_DEADLINE, survey::DEADLINE_MS);
                self.pump(ctx);
            }
            Err(e) => ctx.reply(call, Err(e)),
        }
    }

    /// Answer the caller once the find or scan has nothing left to read.
    fn finish_survey(&mut self, ctx: &mut Ctx) {
        let Some(s) = self.survey.take_if(|s| s.is_done()) else {
            return;
        };
        ctx.cancel_timer(T_DEADLINE);
        let mut result = s.report(&self.label(), ctx.now_ms());
        if let (Ok(out), Some((slot, range, values))) = (result.as_mut(), s.scanned()) {
            // Only where both this scan and an earlier one looked: a narrower scan doesn't make
            // the rest vanish, and a wider one doesn't make everything new.
            let known = self.scanned.entry(slot).or_default();
            if range.clone().any(|a| known.covers(a)) {
                let before: std::collections::BTreeMap<u16, u16> = known
                    .values
                    .range(range.clone())
                    .map(|(a, v)| (*a, *v))
                    .collect();
                let after: std::collections::BTreeMap<u16, u16> = values
                    .iter()
                    .filter(|(a, _)| known.covers(**a))
                    .map(|(a, v)| (*a, *v))
                    .collect();
                out["changed"] = serde_json::json!(enbygg_modbus::scan::compare(&before, &after));
            }
            known.values.retain(|a, _| !range.contains(a));
            known.values.extend(values.iter().map(|(a, v)| (*a, *v)));
            known.cover(range);
        }
        // Results are protocol addresses; `[[plugin.register]]` takes register numbers, which
        // differ by the `offset`. Give both, so what is copied is right.
        if self.offset != 0
            && let Ok(out) = result.as_mut()
        {
            out["offset"] = serde_json::json!(self.offset);
            for key in ["registers", "changed"] {
                if let Some(list) = out[key].as_array_mut() {
                    for r in list {
                        if let Some(a) = r["address"].as_i64() {
                            r["register"] = serde_json::json!(a - i64::from(self.offset));
                        }
                    }
                }
            }
        }
        if let Ok(out) = &result {
            let n = out["found"]
                .as_array()
                .map_or_else(|| out["found"].as_u64().unwrap_or(0), |a| a.len() as u64);
            ctx.info(format!(
                "{}: the {} found {n} in {} s",
                self.label(),
                s.what(),
                out["seconds"]
            ));
        }
        ctx.reply(s.call(), result);
    }

    /// The device's name for messages: its `name`, or where it is.
    fn label(&self) -> String {
        self.device_name
            .clone()
            .unwrap_or_else(|| format!("{}:{}", self.host, self.port))
    }

    fn timed_out(&mut self, ctx: &mut Ctx) {
        let Some(p) = self.pending.take() else {
            return;
        };
        // Units that don't answer are what a find is looking for: no reconnecting over them.
        if !matches!(p.job, Job::Survey { .. }) {
            self.silent += 1;
        }
        self.answered(p.job, Err(MbError::Exception(Exception(NO_ANSWER))), ctx);
        // During a find or scan, silence is mostly what is being looked for (a wrong `unit` is
        // when people search): reconnecting would only end the search. A dropped connection
        // still ends it, through `Closed`.
        if self.silent >= MAX_SILENT && self.survey.is_none() {
            ctx.warn(format!(
                "{} requests in a row went unanswered; reconnecting",
                self.silent
            ));
            ctx.close(CONN);
            self.lost(ctx, "no answers");
            return;
        }
        self.pump(ctx);
    }

    fn unit_silent(&mut self, e: &MbError, ctx: &mut Ctx) {
        if !self.unit_down {
            self.unit_down = true;
            let why = match e {
                MbError::Exception(Exception(NO_ANSWER)) => format!(
                    "no answer within {} ms (check the unit address, and the gateway's baud \
                     rate and parity)",
                    self.timeout_ms
                ),
                other => explain(other),
            };
            ctx.warn(format!("unit {} does not answer: {why}", self.unit));
        }
    }

    fn lost(&mut self, ctx: &mut Ctx, why: &str) {
        let was = self.connected;
        self.connected = false;
        self.unit_down = false;
        self.pending = None;
        self.queue.clear();
        ctx.cancel_timer(T_TIMEOUT);
        ctx.cancel_timer(T_POLL);
        ctx.cancel_timer(T_DEADLINE);
        ctx.cancel_timer(T_IDENTIFY);
        self.poll_armed = false;
        if let Some(s) = self.survey.take() {
            ctx.reply(
                s.call(),
                Err(format!(
                    "lost the connection to {}:{} during the {} ({why})",
                    self.host,
                    self.port,
                    s.what()
                )),
            );
        }
        if self.added {
            ctx.all_unavailable();
        }
        if was {
            ctx.warn(format!("lost {}:{} ({why})", self.host, self.port));
            self.backoff_ms = 1_000;
        } else {
            ctx.debug(format!(
                "could not reach {}:{} ({why})",
                self.host, self.port
            ));
        }
        ctx.timer(T_RECONNECT, self.backoff_ms);
        self.backoff_ms = (self.backoff_ms * 2).min(MAX_BACKOFF_MS);
    }
}

fn entity_for(def: &RegisterDef, device: &DeviceDesc) -> EntityDesc {
    let mut e = match def.shape() {
        Shape::Switch => entity::switch(&def.key, &def.name),
        Shape::Binary => entity::binary_sensor(&def.key, &def.name, def.device_class.as_deref()),
        Shape::Select => {
            let options = def.options();
            let names: Vec<&str> = options.iter().map(|(_, o)| o.as_str()).collect();
            entity::select(&def.key, &def.name, &names)
        }
        Shape::Text => entity::sensor(&def.key, &def.name),
        Shape::Number => {
            let mut s =
                entity::sensor(&def.key, &def.name).state_class(match def.state_class.as_deref() {
                    Some("total") => StateClass::Total,
                    Some("total_increasing") => StateClass::TotalIncreasing,
                    _ => StateClass::Measurement,
                });
            if let Some(u) = &def.unit {
                s = s.unit(u);
            }
            if let Some(c) = &def.device_class {
                s = s.device_class(c);
            }
            if let Some(p) = def.precision {
                s = s.precision(p);
            }
            s
        }
    };
    e = e.device(device.clone());
    if let Some(i) = &def.icon {
        e = e.icon(i);
    }
    if def.diagnostic {
        e = e.diagnostic();
    }
    e
}

/// "Fan level" → "fan level", but "CO2 level" and "PM2.5" stay as they are.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(a), Some(b)) if a.is_uppercase() && !b.is_uppercase() && !b.is_ascii_digit() => {
            a.to_lowercase().chain(s.chars().skip(1)).collect()
        }
        _ => s.to_string(),
    }
}

/// Not a real exception code: marks a request that timed out.
const NO_ANSWER: u8 = 0xFF;

/// Errors that mean the unit itself is unreachable, not that one read is wrong.
fn unit_silent(e: &MbError) -> bool {
    matches!(
        e,
        MbError::Exception(x) if *x == Exception::GATEWAY_TARGET_FAILED
            || *x == Exception::GATEWAY_PATH_UNAVAILABLE
            || x.0 == NO_ANSWER
    )
}

fn table_name(t: Table) -> &'static str {
    match t {
        Table::Coils => "coils",
        Table::DiscreteInputs => "discrete inputs",
        Table::Holding => "holding registers",
        Table::Input => "input registers",
    }
}

fn explain(e: &MbError) -> String {
    match e {
        MbError::Exception(Exception(NO_ANSWER)) => "no answer".into(),
        MbError::Exception(x) if *x == Exception::ILLEGAL_DATA_ADDRESS => format!(
            "{} — is this the right profile, and the right `offset`?",
            x.describe()
        ),
        MbError::Exception(x) => x.describe().into(),
        other => other.to_string(),
    }
}

fn number(config: &Json, key: &str, min: u64, max: u64) -> Result<Option<u64>, String> {
    match config.get(key) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (min..=max).contains(&n) => Ok(Some(n)),
            _ => Err(format!(
                "`{key}` must be a whole number from {min} to {max}, not {v}"
            )),
        },
    }
}

fn flag(config: &Json, key: &str) -> Result<bool, String> {
    match config.get(key) {
        None => Ok(false),
        Some(Json::Bool(b)) => Ok(*b),
        Some(v) => Err(format!("`{key}` must be true or false, not {v}")),
    }
}

enbygg_plugin::export!(Modbus);

#[cfg(test)]
mod tests;
