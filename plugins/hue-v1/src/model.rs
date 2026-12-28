//! The Hue v1 API's lights, sensors and rooms as enbygg entities.
//!
//! `GET /api/<key>/lights`, `/sensors` and `/groups` each return an object keyed by the
//! bridge's number for the item (`"1"`, `"2"` …). Those numbers are reused when an item is
//! deleted and another added, so entities are keyed by the Zigbee `uniqueid` instead, and the
//! number is only used to address the item.

use std::collections::BTreeMap;

use enbygg_plugin::entity::{self, Command, DeviceDesc, EntityDesc, EntityState, StateClass};
use serde_json::{Map, Value as Json, json};

/// Colour temperature range, in mired, of lights too old to report theirs (the LCT001's).
const DEFAULT_CT: (f64, f64) = (153.0, 500.0);

fn s<'a>(v: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

fn text(v: &Json, path: &[&str]) -> Option<String> {
    s(v, path).and_then(Json::as_str).map(str::to_string)
}

fn num(v: &Json, path: &[&str]) -> Option<f64> {
    s(v, path).and_then(Json::as_f64)
}

pub fn mired_to_kelvin(m: f64) -> u32 {
    if m <= 0.0 {
        0
    } else {
        (1_000_000.0 / m).round() as u32
    }
}

/// The `uniqueid` as a key: `00:17:88:01:00:0a:0b:01-0b` becomes `00178801000a0b01-0b`.
fn uid(item: &Json) -> Option<String> {
    let u: String = text(item, &["uniqueid"])?
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    (!u.is_empty()).then_some(u)
}

/// The device part of a `uniqueid` (its MAC), shared by a motion sensor's three sensors.
fn mac(item: &Json) -> Option<String> {
    uid(item).and_then(|u| u.split('-').next().map(str::to_string))
}

/// What an entity stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Light {
        n: String,
    },
    Sensor {
        n: String,
    },
    /// One button of a switch: its number, 1–4.
    Button {
        n: String,
        button: u8,
    },
    /// A battery-powered sensor device's battery, read from this sensor.
    Battery {
        n: String,
    },
}

/// Sensor types that become entities. CLIP sensors (made by apps) and the bridge's Daylight
/// sensor are not devices, so they are left out.
fn sensor_kind(sensor: &Json) -> Option<&'static str> {
    match sensor.get("type")?.as_str()? {
        "ZLLPresence" => Some("motion"),
        "ZLLTemperature" => Some("temperature"),
        "ZLLLightLevel" => Some("light_level"),
        "ZLLSwitch" | "ZGPSwitch" => Some("switch"),
        "ZLLOpenClose" | "ZHAOpenClose" => Some("contact"),
        _ => None,
    }
}

/// A switch's `buttonevent` as (button, event). The dimmer (`ZLLSwitch`) reports `XYYY`: button
/// X, then 000 pressed, 001 held, 002 released after a short press, 003 after a long one. The
/// Hue Tap (`ZGPSwitch`) reports 34, 16, 17 and 18 for its four buttons.
pub fn button_event(kind: &str, code: u64) -> Option<(u8, &'static str)> {
    if kind == "ZGPSwitch" {
        let b = match code {
            34 => 1,
            16 => 2,
            17 => 3,
            18 => 4,
            _ => return None,
        };
        return Some((b, "short_release"));
    }
    let b = u8::try_from(code / 1000)
        .ok()
        .filter(|b| (1..=4).contains(b))?;
    let event = match code % 1000 {
        0 => "initial_press",
        1 => "repeat",
        2 => "short_release",
        3 => "long_release",
        _ => return None,
    };
    Some((b, event))
}

#[derive(Debug, Default, Clone)]
pub struct Bridge {
    pub lights: BTreeMap<String, Json>,
    pub sensors: BTreeMap<String, Json>,
    pub groups: BTreeMap<String, Json>,
}

/// An object keyed by the bridge's numbers, or `None` for anything else (an error reply).
pub fn numbered(v: &Json) -> Option<BTreeMap<String, Json>> {
    let o = v.as_object()?;
    Some(
        o.iter()
            .filter(|(k, v)| {
                !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) && v.is_object()
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

/// The first error in a v1 reply (`[{"error": {"type": 1, …}}]`): its type and description.
pub fn error(v: &Json) -> Option<(u64, String)> {
    let e = v.as_array()?.iter().find_map(|x| x.get("error"))?;
    Some((
        e.get("type").and_then(Json::as_u64).unwrap_or(0),
        text(e, &["description"]).unwrap_or_default(),
    ))
}

impl Bridge {
    fn room_of(&self, light: &str) -> Option<String> {
        self.groups.values().find_map(|g| {
            if text(g, &["type"]).as_deref() != Some("Room") {
                return None;
            }
            let has = g
                .get("lights")?
                .as_array()?
                .iter()
                .any(|l| l.as_str() == Some(light));
            has.then(|| text(g, &["name"])).flatten()
        })
    }

    fn device(&self, id: &str, name: &str, item: &Json, room: Option<String>) -> DeviceDesc {
        let mut d = DeviceDesc::new(id, name);
        if let Some(v) = text(item, &["manufacturername"]) {
            d = d.manufacturer(&v);
        }
        let model = match (text(item, &["productname"]), text(item, &["modelid"])) {
            (Some(p), Some(m)) => Some(format!("{p} ({m})")),
            (p, m) => p.or(m),
        };
        if let Some(m) = model {
            d = d.model(&m);
        }
        if let Some(v) = text(item, &["swversion"]) {
            d = d.sw_version(&v);
        }
        if let Some(r) = room {
            d = d.room(&r);
        }
        d
    }

    /// A sensor device's name: the motion sensor's or switch's own name (what the user named
    /// in the Hue app), else this sensor's.
    fn sensor_device_name(&self, sensor: &Json) -> String {
        let own = text(sensor, &["name"]).unwrap_or_else(|| "Hue sensor".into());
        let Some(m) = mac(sensor) else { return own };
        self.sensors
            .values()
            .filter(|x| mac(x).as_deref() == Some(m.as_str()))
            .find(|x| matches!(sensor_kind(x), Some("motion" | "switch")))
            .and_then(|x| text(x, &["name"]))
            .unwrap_or(own)
    }

    fn ct_range(light: &Json) -> (f64, f64) {
        match (
            num(light, &["capabilities", "control", "ct", "min"]),
            num(light, &["capabilities", "control", "ct", "max"]),
        ) {
            (Some(lo), Some(hi)) if lo > 0.0 && hi >= lo => (lo, hi),
            _ => DEFAULT_CT,
        }
    }

    /// Every entity: key → (description, what it is).
    pub fn entities(&self) -> BTreeMap<String, (EntityDesc, Item)> {
        let mut out = BTreeMap::new();
        for (n, l) in &self.lights {
            let key = uid(l).map_or_else(|| format!("light-{n}"), |u| format!("l-{u}"));
            let name = text(l, &["name"]).unwrap_or_else(|| format!("Hue light {n}"));
            let st = l.get("state").cloned().unwrap_or(Json::Null);
            let ct = st.get("ct").map(|_| {
                let (lo, hi) = Self::ct_range(l);
                (mired_to_kelvin(hi), mired_to_kelvin(lo))
            });
            let dev_id = mac(l).unwrap_or_else(|| key.clone());
            let device = self.device(&dev_id, &name, l, self.room_of(n));
            let desc = entity::light(&key, &name, st.get("bri").is_some(), ct).device(device);
            out.insert(key, (desc, Item::Light { n: n.clone() }));
        }
        for (n, x) in &self.sensors {
            let Some(kind) = sensor_kind(x) else {
                continue;
            };
            let key = uid(x).map_or_else(|| format!("sensor-{n}"), |u| format!("s-{u}"));
            let dev_name = self.sensor_device_name(x);
            let dev_id = mac(x).unwrap_or_else(|| key.clone());
            let device = self.device(&dev_id, &dev_name, x, None);
            let item = Item::Sensor { n: n.clone() };
            match kind {
                "motion" => {
                    let d =
                        entity::binary_sensor(&key, &format!("{dev_name} Motion"), Some("motion"));
                    out.insert(key.clone(), (d.device(device.clone()), item));
                }
                "contact" => {
                    let d =
                        entity::binary_sensor(&key, &format!("{dev_name} Contact"), Some("door"));
                    out.insert(key.clone(), (d.device(device.clone()), item));
                }
                "temperature" => {
                    let d = entity::sensor(&key, &format!("{dev_name} Temperature"))
                        .device_class("temperature")
                        .unit("°C")
                        .state_class(StateClass::Measurement)
                        .precision(1);
                    out.insert(key.clone(), (d.device(device.clone()), item));
                }
                "light_level" => {
                    let d = entity::sensor(&key, &format!("{dev_name} Illuminance"))
                        .device_class("illuminance")
                        .unit("lx")
                        .state_class(StateClass::Measurement)
                        .precision(0);
                    out.insert(key.clone(), (d.device(device.clone()), item));
                }
                _ => {
                    for b in 1..=4u8 {
                        let k = format!("{key}-b{b}");
                        let d = entity::sensor(&k, &format!("{dev_name} Button {b}"))
                            .icon("mdi:gesture-tap-button")
                            .device(device.clone());
                        out.insert(
                            k,
                            (
                                d,
                                Item::Button {
                                    n: n.clone(),
                                    button: b,
                                },
                            ),
                        );
                    }
                }
            }
            // One battery per device, from whichever of its sensors comes first.
            if num(x, &["config", "battery"]).is_some() {
                let k = format!("b-{dev_id}");
                out.entry(k.clone()).or_insert_with(|| {
                    let d = entity::sensor(&k, &format!("{dev_name} Battery"))
                        .device_class("battery")
                        .unit("%")
                        .state_class(StateClass::Measurement)
                        .diagnostic()
                        .device(device);
                    (d, Item::Battery { n: n.clone() })
                });
            }
        }
        out
    }

    pub fn reachable(&self, item: &Item) -> bool {
        let v = match item {
            Item::Light { n } => self
                .lights
                .get(n)
                .and_then(|l| s(l, &["state", "reachable"])),
            Item::Sensor { n } | Item::Button { n, .. } | Item::Battery { n } => self
                .sensors
                .get(n)
                .and_then(|x| s(x, &["config", "reachable"])),
        };
        v.and_then(Json::as_bool).unwrap_or(true)
    }

    /// The state to show, and for sensors the time the bridge last updated it, so that a
    /// button pressed twice the same way still counts twice.
    pub fn state(&self, item: &Item) -> Option<(EntityState, Option<String>)> {
        match item {
            Item::Light { n } => {
                let st = self.lights.get(n)?.get("state")?;
                let brightness =
                    num(st, &["bri"]).map(|b| (b * 255.0 / 254.0).round().clamp(0.0, 255.0) as u8);
                let color_temp_kelvin = num(st, &["ct"])
                    .filter(|_| text(st, &["colormode"]).as_deref() == Some("ct"))
                    .map(mired_to_kelvin)
                    .filter(|k| *k > 0);
                Some((
                    EntityState::Light {
                        on: s(st, &["on"]).and_then(Json::as_bool),
                        brightness,
                        color_temp_kelvin,
                    },
                    None,
                ))
            }
            Item::Sensor { n } => {
                let x = self.sensors.get(n)?;
                let st = x.get("state")?;
                let stamp = text(st, &["lastupdated"]);
                let state = match sensor_kind(x)? {
                    "motion" => EntityState::On {
                        on: s(st, &["presence"]).and_then(Json::as_bool),
                    },
                    "contact" => EntityState::On {
                        on: s(st, &["open"]).and_then(Json::as_bool),
                    },
                    // Hundredths of a degree.
                    "temperature" => EntityState::Number {
                        value: num(st, &["temperature"]).map(|t| t / 100.0),
                    },
                    // 10000 × log10(lux) + 1, as in v2.
                    "light_level" => EntityState::Number {
                        value: num(st, &["lightlevel"])
                            .map(|v| (10f64.powf((v - 1.0) / 10_000.0) * 10.0).round() / 10.0),
                    },
                    _ => return None,
                };
                Some((state, stamp))
            }
            Item::Button { n, button } => {
                let x = self.sensors.get(n)?;
                let kind = text(x, &["type"])?;
                let code = num(x, &["state", "buttonevent"])? as u64;
                let (b, event) = button_event(&kind, code)?;
                (b == *button).then(|| {
                    (
                        EntityState::Text {
                            value: Some(event.to_string()),
                        },
                        text(x, &["state", "lastupdated"]),
                    )
                })
            }
            Item::Battery { n } => Some((
                EntityState::Number {
                    value: num(self.sensors.get(n)?, &["config", "battery"]),
                },
                None,
            )),
        }
    }

    /// Apply a command's success reply (`[{"success": {"/lights/1/state/on": true}}]`) to the
    /// light, so its state shows before the next poll.
    pub fn applied(&mut self, reply: &Json) {
        for ok in reply
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.get("success")?.as_object())
        {
            for (path, v) in ok {
                let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                if let ["lights", n, "state", field] = parts[..]
                    && let Some(st) = self
                        .lights
                        .get_mut(n)
                        .and_then(|l| l.get_mut("state"))
                        .and_then(Json::as_object_mut)
                {
                    st.insert(field.to_string(), v.clone());
                    if field == "ct" {
                        st.insert("colormode".into(), json!("ct"));
                    }
                }
            }
        }
    }
}

/// The `PUT /api/<key>/lights/<n>/state` body for a command.
pub fn light_command(light: &Json, c: &Command) -> Json {
    let mut m = Map::new();
    // Tenths of a second.
    let tt = |t: &Option<f32>| t.map(|t| json!((t * 10.0).round().max(0.0) as i64));
    match c {
        Command::TurnOn {
            brightness: Some(0),
            transition,
            ..
        } => {
            m.insert("on".into(), json!(false));
            if let Some(t) = tt(transition) {
                m.insert("transitiontime".into(), t);
            }
        }
        Command::TurnOn {
            brightness,
            color_temp_kelvin,
            transition,
        } => {
            m.insert("on".into(), json!(true));
            if let Some(b) = brightness {
                let bri = (f64::from(*b) * 254.0 / 255.0).round().clamp(1.0, 254.0) as i64;
                m.insert("bri".into(), json!(bri));
            }
            if let Some(k) = color_temp_kelvin
                && *k > 0
                && s(light, &["state", "ct"]).is_some()
            {
                let (lo, hi) = Bridge::ct_range(light);
                let ct = (1_000_000.0 / f64::from(*k)).round().clamp(lo, hi) as i64;
                m.insert("ct".into(), json!(ct));
            }
            if let Some(t) = tt(transition) {
                m.insert("transitiontime".into(), t);
            }
        }
        Command::TurnOff { transition } => {
            m.insert("on".into(), json!(false));
            if let Some(t) = tt(transition) {
                m.insert("transitiontime".into(), t);
            }
        }
        Command::SelectOption { .. } | Command::SendMessage { .. } => {}
    }
    Json::Object(m)
}
