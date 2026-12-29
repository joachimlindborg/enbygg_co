//! Modbus devices on a PLC node's RS-485 bus, as enbygg entities.
//!
//! ```toml
//! [[plc_nodes.modbus]]
//! node = "StamPLC"                    # the PLC node whose RS-485 port the device is on
//! name = "Ventilation"
//! profile = "systemair-residential"   # the Modbus plugin's profiles
//! # unit = 1                          # the device's Modbus address
//! # baud = 9600                       # parity = "none" | "even" | "odd", stop_bits = 1
//! # poll = 10                         # seconds between reads
//! # room = "Pannrum"
//! # read_only = true                  # never write, whatever the profile allows
//! ```
//!
//! The entities exist from the start, unavailable until the node reports values. enbygg sends
//! the node the resolved registers in a signed `bus` message; the node polls the bus itself and
//! sends `values`; writes from enbygg go to the node as signed `bus_write` commands.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use enbygg_core::domains::select::{self, Select, SelectHandle};
use enbygg_core::domains::sensor::{
    self, BinarySensorHandle, SensorHandle, SensorSpec, SensorValue, StateClass,
};
use enbygg_core::domains::switch::{self, Switch, SwitchHandle};
use enbygg_core::entity::{EntityHandle, EntityInfo};
use enbygg_core::registry::EntityCategory;
use enbygg_core::{DeviceInfo, Hass, ServiceError, async_trait};
use enbygg_modbus::profile::{self, RegisterDef, Resolved, Shape};
use enbygg_plc_node::bus::{self as nbus, MODEL_KEY};
use enbygg_plc_node::protocol::sha256_hex;
use parking_lot::Mutex;
use serde_json::{Map, Value as Json, json};

use crate::Inner;

const DEFAULT_POLL_S: u64 = 10;

/// One `[[plc_nodes.modbus]]` device, checked.
#[derive(Clone, Debug)]
pub struct ModbusDevice {
    /// The node it is on: its name or id.
    pub node: String,
    /// Its key on the bus: the name, lowercase with `_`.
    pub key: String,
    pub name: String,
    pub room: Option<String>,
    pub unit: u8,
    pub poll_ms: u64,
    pub baud: u32,
    pub parity: String,
    pub stop_bits: u8,
    pub read_only: bool,
    pub registers: Resolved,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
}

/// Read the `[[plc_nodes.modbus]]` list.
pub fn devices(list: &[Json]) -> Result<Vec<ModbusDevice>, String> {
    let mut out: Vec<ModbusDevice> = Vec::new();
    for (i, c) in list.iter().enumerate() {
        let at = format!("[[plc_nodes.modbus]] number {}", i + 1);
        let text = |k: &str| {
            c.get(k)
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let num = |k: &str, min: u64, max: u64| -> Result<Option<u64>, String> {
            match c.get(k) {
                None => Ok(None),
                Some(v) => v
                    .as_u64()
                    .filter(|n| (min..=max).contains(n))
                    .map(Some)
                    .ok_or_else(|| {
                        format!("{at}: `{k}` must be a whole number {min}–{max}, not {v}")
                    }),
            }
        };
        let known = [
            "node",
            "name",
            "profile",
            "unit",
            "baud",
            "parity",
            "stop_bits",
            "poll",
            "room",
            "read_only",
            "register",
            "offset",
            "allow_persistent_writes",
        ];
        if let Some(k) = c
            .as_object()
            .and_then(|o| o.keys().find(|k| !known.contains(&k.as_str())))
        {
            return Err(format!(
                "{at}: unknown setting `{k}`; the settings are {}",
                known.join(", ")
            ));
        }
        let node = text("node").ok_or(format!("{at}: set `node` to the PLC node's name"))?;
        let p = match text("profile") {
            Some(name) => {
                let t = profile::builtin(name).ok_or_else(|| {
                    format!(
                        "{at}: no profile `{name}`; the profiles are {}",
                        profile::builtin_names()
                    )
                })?;
                Some(profile::parse(t).map_err(|e| format!("{at}: profile `{name}`: {e}"))?)
            }
            None => None,
        };
        let extra: Vec<RegisterDef> = match c.get("register") {
            Some(v) => {
                serde_json::from_value(v.clone()).map_err(|e| format!("{at}: `register`: {e}"))?
            }
            None => Vec::new(),
        };
        let offset = match c.get("offset") {
            Some(o) => Some(
                o.as_i64()
                    .and_then(|o| i32::try_from(o).ok())
                    .filter(|o| (-1_000..=1_000).contains(o))
                    .ok_or(format!("{at}: `offset` must be a small whole number"))?,
            ),
            None => None,
        };
        let flag = |k: &str| c.get(k).and_then(Json::as_bool).unwrap_or(false);
        // A device with neither is there to be scanned (`plc_nodes.modbus_scan`): the node polls
        // nothing from it until it has registers.
        let registers = if p.is_none() && extra.is_empty() {
            Resolved {
                registers: Vec::new(),
                offset: offset.unwrap_or(0),
                max_block: 1,
                max_gap: 0,
                identify: None,
            }
        } else {
            Resolved::new(p.as_ref(), extra, offset, flag("allow_persistent_writes"))
                .map_err(|e| format!("{at}: {e}"))?
        };
        let name = text("name")
            .map(str::to_string)
            .or_else(|| p.as_ref().and_then(|p| p.model.clone()))
            .unwrap_or_else(|| {
                format!(
                    "Modbus unit {}",
                    num("unit", 1, 247).ok().flatten().unwrap_or(1)
                )
            });
        let key = slug(&name);
        if out
            .iter()
            .any(|d| d.key == key && d.node.eq_ignore_ascii_case(node))
        {
            return Err(format!("{at}: {node} already has a device called {name}"));
        }
        let parity = text("parity").unwrap_or("none").to_lowercase();
        if !matches!(parity.as_str(), "none" | "even" | "odd") {
            return Err(format!(
                "{at}: `parity` is none, even or odd, not `{parity}`"
            ));
        }
        out.push(ModbusDevice {
            node: node.to_string(),
            key,
            name,
            room: text("room").map(str::to_string),
            unit: num("unit", 1, 247)?.unwrap_or(1) as u8,
            poll_ms: num("poll", 1, 86_400)?.unwrap_or(DEFAULT_POLL_S) * 1_000,
            baud: num("baud", 1_200, 115_200)?.unwrap_or(9_600) as u32,
            parity,
            stop_bits: num("stop_bits", 1, 2)?.unwrap_or(1) as u8,
            read_only: flag("read_only"),
            registers,
            manufacturer: p.as_ref().and_then(|p| p.manufacturer.clone()),
            model: p.as_ref().and_then(|p| p.model.clone()),
        });
    }
    // One bus per node: its devices share the serial settings.
    for d in &out {
        if let Some(o) = out.iter().find(|o| {
            o.node.eq_ignore_ascii_case(&d.node)
                && (o.baud, &o.parity, o.stop_bits) != (d.baud, &d.parity, d.stop_bits)
        }) {
            return Err(format!(
                "{} and {} are on the same RS-485 bus ({}) but have different serial settings",
                d.name, o.name, d.node
            ));
        }
    }
    Ok(out)
}

/// "Ventilation unit" → "ventilation_unit".
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

/// "Fan level" → "fan level", but "CO2 level" stays as it is.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(a), Some(b)) if a.is_uppercase() && !b.is_uppercase() && !b.is_ascii_digit() => {
            a.to_lowercase().chain(s.chars().skip(1)).collect()
        }
        _ => s.to_string(),
    }
}

enum Ent {
    Sensor(SensorHandle),
    Binary(BinarySensorHandle),
    Select(SelectHandle),
    Switch(SwitchHandle),
}

/// A device and its entities.
pub(crate) struct BusDevice {
    pub cfg: ModbusDevice,
    dev: usize,
    device: DeviceInfo,
    shared: Weak<Mutex<Inner>>,
    entities: BTreeMap<String, Ent>,
    /// Register key → entity id, for the node's program. A register only some models have is
    /// in it once the model is known, or from the start when an earlier run made its entity,
    /// so the message the node keeps doesn't change at each start.
    pub entity_ids: BTreeMap<String, String>,
    /// The model in use: the first named reading, or a new one two readings in a row agreed
    /// on.
    model: Option<String>,
    /// Two readings in a row agreed on `model`. Until then other models' entries are only
    /// set aside, not deleted, so a wrong first reading loses nothing.
    model_sure: bool,
    /// The last model reading, waiting for a second one to agree.
    model_seen: Option<String>,
    /// A model value the profile doesn't name was logged.
    model_odd: bool,
}

/// Make every device's entities, unavailable until values come. Registers that only some
/// models have wait for the device to say what it is.
pub(crate) fn add_entities(
    hass: &Hass,
    shared: &Weak<Mutex<Inner>>,
    list: Vec<ModbusDevice>,
) -> Vec<BusDevice> {
    let mut out = Vec::new();
    for (dev, cfg) in list.into_iter().enumerate() {
        let mut device = DeviceInfo::new(
            crate::PLATFORM,
            &format!("{}:{}", cfg.node.to_lowercase(), cfg.key),
        )
        .name(&cfg.name);
        if let Some(m) = &cfg.manufacturer {
            device = device.manufacturer(m);
        }
        if let Some(m) = &cfg.model {
            device = device.model(m);
        }
        if let Some(r) = &cfg.room {
            device = device.suggested_area(r);
        }
        // Read before any entity registers the device with the profile's model.
        let last = last_model(hass, &cfg, &device);
        if let Some(m) = &last {
            device = device.model(m);
        }
        let mut d = BusDevice {
            cfg,
            dev,
            device,
            shared: shared.clone(),
            entities: BTreeMap::new(),
            entity_ids: BTreeMap::new(),
            model: None,
            model_seen: None,
            model_sure: false,
            model_odd: false,
        };
        let defs: Vec<RegisterDef> = d
            .cfg
            .registers
            .registers
            .iter()
            .filter(|r| r.models.is_empty())
            .cloned()
            .collect();
        for def in &defs {
            if let Some(id) = d.add(hass, def) {
                d.entity_ids.insert(def.key.clone(), id);
            }
        }
        // Registers only some models have: an entry an earlier run made says this unit has it,
        // if it fits the model the last run found (stored on the device). Entries the user
        // changed are kept for every model, so without that they'd say nothing.
        for def in d
            .cfg
            .registers
            .registers
            .iter()
            .filter(|r| !r.models.is_empty() && last.as_deref().is_none_or(|m| r.fits(Some(m))))
        {
            let uid = d.unique_id(def);
            if let Some(e) = hass
                .entities()
                .filter(|e| e.platform == crate::PLATFORM && e.unique_id == uid)
                .first()
            {
                d.entity_ids
                    .insert(def.key.clone(), e.entity_id.as_str().to_string());
            }
        }
        tracing::info!(
            "plc nodes: {} on {}'s RS-485 bus: {} entities, read every {} s",
            d.cfg.name,
            d.cfg.node,
            d.entities.len(),
            d.cfg.poll_ms / 1_000
        );
        out.push(d);
    }
    out
}

impl BusDevice {
    fn unique_id(&self, def: &RegisterDef) -> String {
        format!(
            "{}:{}:{}",
            self.cfg.node.to_lowercase(),
            self.cfg.key,
            def.key
        )
    }

    /// Make the entity of one register, unavailable until a value comes; its entity id.
    fn add(&mut self, hass: &Hass, def: &RegisterDef) -> Option<String> {
        let (dev, cfg) = (self.dev, &self.cfg);
        let mut info = EntityInfo::new(crate::PLATFORM, &self.unique_id(def))
            .name(&format!("{} {}", cfg.name, lower_first(&def.name)))
            .device(self.device.clone());
        if let Some(i) = &def.icon {
            info = info.icon(i);
        }
        if def.diagnostic {
            info = info.category(EntityCategory::Diagnostic);
        }
        let target = || {
            Arc::new(Target {
                dev,
                key: def.key.clone(),
                shared: self.shared.clone(),
            })
        };
        let made = match def.shape() {
            Shape::Number | Shape::Text => {
                if let Some(c) = &def.device_class {
                    info = info.device_class(c);
                }
                let spec = if def.shape() == Shape::Number {
                    SensorSpec {
                        unit_of_measurement: def.unit.clone(),
                        state_class: Some(match def.state_class.as_deref() {
                            Some("total") => StateClass::Total,
                            Some("total_increasing") => StateClass::TotalIncreasing,
                            _ => StateClass::Measurement,
                        }),
                        precision: def.precision.map(usize::from),
                    }
                } else {
                    SensorSpec::default()
                };
                sensor::add(hass, info, spec)
                    .map(Ent::Sensor)
                    .map_err(|e| e.to_string())
            }
            Shape::Binary => {
                if let Some(c) = &def.device_class {
                    info = info.device_class(c);
                }
                sensor::add_binary(hass, info)
                    .map(Ent::Binary)
                    .map_err(|e| e.to_string())
            }
            Shape::Select => {
                let options = def.options().into_iter().map(|(_, o)| o).collect();
                let mut handle = None;
                match select::add(hass, info, options, |h| {
                    handle = Some(h);
                    target()
                }) {
                    Ok(_) => handle
                        .map(Ent::Select)
                        .ok_or_else(|| "no handle".to_string()),
                    Err(e) => Err(e.to_string()),
                }
            }
            Shape::Switch => {
                let mut handle = None;
                match switch::add(hass, info, |h| {
                    handle = Some(h);
                    target()
                }) {
                    Ok(_) => handle
                        .map(Ent::Switch)
                        .ok_or_else(|| "no handle".to_string()),
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        match made {
            Ok(e) => {
                let h = match &e {
                    Ent::Sensor(h) => h.entity(),
                    Ent::Binary(h) => h.entity(),
                    Ent::Select(h) => h.entity(),
                    Ent::Switch(h) => h.entity(),
                };
                h.set_unavailable();
                let id = h.entity_id().to_string();
                self.entities.insert(def.key.clone(), e);
                Some(id)
            }
            Err(e) => {
                tracing::warn!("plc nodes: {}: cannot make {}: {e}", cfg.name, def.key);
                None
            }
        }
    }

    /// The device said what model it is: make the entities only it has, and drop old ones of
    /// registers it doesn't have (from before profiles said which models have them).
    /// One reading of the model register. The first named reading is used at once: a node
    /// sends its values (with the model) only when one changes, so a second can be long in
    /// coming. Other models' entries are deleted only once two readings in a row agree, and
    /// a model that two readings agreed on changes only when two agree on another. A value the
    /// profile doesn't name changes nothing. Returns whether the entity ids the node's program
    /// uses changed, so its `bus` message is sent again.
    fn model_reading(&mut self, hass: &Hass, raw: &str) -> bool {
        let named = self
            .cfg
            .registers
            .identify
            .as_ref()
            .and_then(|i| i.values.get(raw).cloned());
        let Some(named) = named else {
            if !self.model_odd {
                self.model_odd = true;
                tracing::warn!(
                    "plc nodes: {} on {} says model {raw}, which its profile doesn't name: \
                     registers only some models have stay out",
                    self.cfg.name,
                    self.cfg.node
                );
            }
            self.model_seen = None;
            return false;
        };
        let agreed = self.model_seen.as_deref() == Some(named.as_str());
        self.model_seen = Some(named.clone());
        if self.model.as_deref() == Some(named.as_str()) {
            if agreed && !self.model_sure {
                self.model_sure = true;
                self.model_confirmed(hass, &named);
                return self.model_known(hass, &named, true);
            }
            return false;
        }
        if self.model_sure && !agreed {
            return false;
        }
        tracing::info!(
            "plc nodes: {} answers on {}: {named}",
            self.cfg.name,
            self.cfg.node
        );
        self.model = Some(named.clone());
        self.model_sure = agreed;
        if agreed {
            self.model_confirmed(hass, &named);
        }
        self.model_known(hass, &named, agreed)
    }

    /// Two readings agreed: the device page shows the model, and the next start knows it (see
    /// `add_entities`).
    fn model_confirmed(&mut self, hass: &Hass, model: &str) {
        self.device = std::mem::take(&mut self.device).model(model);
        hass.register_device(&self.device);
    }

    /// The model is known: set other models' entities aside, add this model's, and point the
    /// node's program at them. Once the model is `sure`, other models' entries are deleted,
    /// apart from those the user changed. Returns whether the program's entity ids changed.
    fn model_known(&mut self, hass: &Hass, model: &str, sure: bool) -> bool {
        let model = Some(model);
        let before = self.entity_ids.clone();
        let defs: Vec<RegisterDef> = self
            .cfg
            .registers
            .registers
            .iter()
            .filter(|r| !r.models.is_empty())
            .cloned()
            .collect();
        // Removed first, so an entity of this model can take the id another one had.
        for def in defs.iter().filter(|d| !d.fits(model)) {
            self.entity_ids.remove(&def.key);
            // A model read earlier (a wrong reading, now corrected) may have added it.
            if let Some(ent) = self.entities.remove(&def.key) {
                let id = handle(&ent).entity_id().to_string();
                let changed = hass.entities().get(&id).is_some_and(|e| e.customised());
                if sure && !changed {
                    drop_entity(hass, &ent);
                } else {
                    // Out of its domain, so it takes no commands, and deletable by the user.
                    // Its entry stays: the user changed it, or the model may yet read
                    // otherwise.
                    leave_domain(hass, &ent);
                    hass.release_entity(&id);
                    if changed {
                        kept_log(&id);
                    }
                }
                continue;
            }
            // Entries an earlier run (or an unconfirmed reading) left: deleted once sure.
            if !sure {
                continue;
            }
            let uid = self.unique_id(def);
            for e in hass
                .entities()
                .filter(|e| e.platform == crate::PLATFORM && e.unique_id == uid)
            {
                if e.customised() {
                    kept_log(e.entity_id.as_str());
                } else if hass.remove_entity(e.entity_id.as_str()).is_ok() {
                    tracing::info!(
                        "plc nodes: removed {}: {} doesn't have it",
                        e.entity_id,
                        self.cfg.name
                    );
                }
            }
        }
        for def in defs.iter().filter(|d| d.fits(model)) {
            // An entry kept from before takes the same entity id again.
            if !self.entities.contains_key(&def.key) {
                self.add(hass, def);
            }
            if let Some(ent) = self.entities.get(&def.key) {
                let id = handle(ent).entity_id().to_string();
                self.entity_ids.insert(def.key.clone(), id);
            }
        }
        self.entity_ids != before
    }
}

/// The model an earlier run confirmed for this device, which it wrote on the device's registry
/// entry; `None` when it isn't one the profile names.
fn last_model(hass: &Hass, cfg: &ModbusDevice, device: &DeviceInfo) -> Option<String> {
    let identify = cfg.registers.identify.as_ref()?;
    let id = device.identifiers.first()?;
    let model = hass
        .devices()
        .list()
        .into_iter()
        .find(|x| x.identifiers.contains(id))?
        .model?;
    identify
        .values
        .values()
        .any(|v| *v == model)
        .then_some(model)
}

fn handle(ent: &Ent) -> &EntityHandle {
    match ent {
        Ent::Sensor(h) => h.entity(),
        Ent::Binary(h) => h.entity(),
        Ent::Select(h) => h.entity(),
        Ent::Switch(h) => h.entity(),
    }
}

fn kept_log(id: &str) {
    tracing::info!(
        "plc nodes: {id} is no longer used, but you changed it, so it stays (unavailable) until \
         you delete it"
    );
}

/// Remove an entity this run made: its state, its registry entry, and its domain's copy.
/// Take the entity out of its domain, so service calls no longer reach it.
fn leave_domain(hass: &Hass, ent: &Ent) {
    let id = handle(ent).entity_id().to_string();
    match ent {
        Ent::Select(_) => {
            select::remove(hass, &id);
        }
        Ent::Switch(_) => {
            switch::remove(hass, &id);
        }
        Ent::Sensor(_) | Ent::Binary(_) => {}
    }
}

fn drop_entity(hass: &Hass, ent: &Ent) {
    let entity = handle(ent);
    let id = entity.entity_id().to_string();
    leave_domain(hass, ent);
    entity.remove();
    tracing::info!("plc nodes: removed {id}");
}

/// Whether device `d` is on the node with this id and hello.
pub(crate) fn on_node(d: &BusDevice, id: &str, hello: &Json) -> bool {
    d.cfg.node.eq_ignore_ascii_case(id)
        || hello["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(&d.cfg.node))
}

/// The `bus` message for a node's devices, with its hash.
pub(crate) fn bus_message(devices: &[&BusDevice]) -> Json {
    let first = devices.first().map(|d| &d.cfg);
    let mut msg = json!({
        "baud": first.map_or(9_600, |c| c.baud),
        "parity": first.map_or("none", |c| c.parity.as_str()),
        "stop_bits": first.map_or(1, |c| c.stop_bits),
        "devices": devices.iter().map(|d| json!({
            "key": d.cfg.key,
            "unit": d.cfg.unit,
            "poll_ms": d.cfg.poll_ms,
            "registers": d.cfg.registers.for_node(),
            "entities": d.entity_ids,
        })).collect::<Vec<_>>(),
    });
    let hash = sha256_hex(msg.to_string().as_bytes());
    msg["hash"] = json!(hash);
    msg
}

/// The node's `values`: states for the entities. Returns whether the node's `bus` message
/// changed (the model became known), so it is sent again.
pub(crate) fn apply_values(
    hass: &Hass,
    devices: &mut [BusDevice],
    id: &str,
    hello: &Json,
    values: &Json,
) -> bool {
    let mut bus_changed = false;
    for d in devices.iter_mut().filter(|d| on_node(d, id, hello)) {
        let v = &values["devices"][d.cfg.key.as_str()];
        let online = v["online"] == true;
        if online && let Some(model) = v["values"][MODEL_KEY].as_f64() {
            bus_changed |= d.model_reading(hass, &(model as i64).to_string());
        }
        for def in &d.cfg.registers.registers {
            let Some(e) = d.entities.get(&def.key) else {
                continue;
            };
            let value = &v["values"][def.key.as_str()];
            if !online || value.is_null() {
                match e {
                    Ent::Sensor(h) => h.set(SensorValue::Unavailable),
                    Ent::Binary(h) => h.entity().set_unavailable(),
                    Ent::Select(h) => h.entity().set_unavailable(),
                    Ent::Switch(h) => h.entity().set_unavailable(),
                }
                continue;
            }
            match e {
                Ent::Sensor(h) => match def.shape() {
                    Shape::Number => match value.as_f64() {
                        Some(n) => h.set(SensorValue::Number(n)),
                        None => h.set(SensorValue::Unknown),
                    },
                    _ => match nbus::entity_state(def, value) {
                        Some(t) => h.set(SensorValue::Text(t)),
                        None => h.set(SensorValue::Unknown),
                    },
                },
                Ent::Binary(h) => h.set(value.as_bool()),
                Ent::Switch(h) => h.update(value.as_bool()),
                Ent::Select(h) => h.update(nbus::entity_state(def, value).as_deref()),
            }
        }
    }
    bus_changed
}

/// A select or switch of a bus device: its commands become `bus_write`s to the node.
struct Target {
    dev: usize,
    key: String,
    shared: Weak<Mutex<Inner>>,
}

impl Target {
    fn write(&self, service: &str, data: Map<String, Json>) -> Result<(), ServiceError> {
        let shared = self
            .shared
            .upgrade()
            .ok_or_else(|| ServiceError::Failed("PLC nodes stopped".into()))?;
        let mut g = shared.lock();
        let d = g
            .buses
            .get(self.dev)
            .ok_or_else(|| ServiceError::Failed("no such device".into()))?;
        let name = d.cfg.name.clone();
        if d.cfg.read_only {
            return Err(ServiceError::Failed(format!(
                "{name} is read-only (`read_only = true`)"
            )));
        }
        let def = d
            .cfg
            .registers
            .registers
            .iter()
            .find(|r| r.key == self.key)
            .ok_or_else(|| ServiceError::Failed("no such register".into()))?;
        let value = nbus::command_value(def, service, &data).map_err(ServiceError::Failed)?;
        let (node, key) = (d.cfg.node.clone(), d.cfg.key.clone());
        let id = g
            .find(&node)
            .map_err(|e| ServiceError::Failed(format!("{name}: {e}")))?;
        g.command(
            &id,
            json!({"cmd": "bus_write", "device": key, "key": self.key, "value": value}),
        )
        .map_err(ServiceError::Failed)
    }
}

#[async_trait]
impl Select for Target {
    async fn select_option(&self, option: &str) -> Result<(), ServiceError> {
        let mut data = Map::new();
        data.insert("option".into(), json!(option));
        self.write("select_option", data)
    }
}

#[async_trait]
impl Switch for Target {
    async fn turn_on(&self) -> Result<(), ServiceError> {
        self.write("turn_on", Map::new())
    }

    async fn turn_off(&self) -> Result<(), ServiceError> {
        self.write("turn_off", Map::new())
    }
}
