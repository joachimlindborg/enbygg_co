#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use enbygg_modbus::pdu::{self, ServerRequest};
use enbygg_plugin::testing::Harness;
use enbygg_plugin::{Action, EntityState, Event, Kind};
use serde_json::json;

use super::*;

/// A Systemair VTC 700 as the D24810 manual describes it: registers numbered from 1, so
/// register N lives at protocol address N − 1. Unlisted registers read 0.
struct FakeUnit {
    holding: BTreeMap<u16, u16>,
    unit: u8,
    writes: Vec<(u16, u16)>,
    /// Log lines the plugin wrote while the fake answered.
    log: Vec<String>,
    /// Answer nothing (a dead bus behind the gateway).
    mute: bool,
    /// Addresses from here up don't exist (an exception), if set.
    limit: Option<u16>,
    /// Answer whatever unit address a request names, like a plain Modbus TCP device.
    any_unit: bool,
    /// Requests to other units get no answer at all (a gateway that stays quiet).
    quiet_others: bool,
    /// Only single reads of every tenth register are answered; the rest get silence.
    sparse: bool,
    /// The plugin's answers to service calls.
    replies: Vec<(u32, Result<serde_json::Value, String>)>,
    /// Reads that include one of these addresses fail with an exception.
    broken: Vec<u16>,
    /// Every remove_entity the plugin sent.
    removed: Vec<String>,
    /// Answers for the model register (address 500) in turn, before `holding`'s.
    model_reads: std::collections::VecDeque<u16>,
    /// Reads that include one of these addresses get no answer from the unit (the gateway
    /// says so).
    unanswered: Vec<u16>,
    /// Reads that included address 500.
    reads_500: usize,
}

impl FakeUnit {
    fn vtc700() -> Self {
        let mut h = BTreeMap::new();
        let mut set = |reg: u16, v: i32| {
            h.insert(reg - 1, v as u16);
        };
        set(501, 5); // VTC 700
        set(502, 1);
        set(503, 22);
        set(504, 3);
        set(101, 2); // Normal
        set(111, 1890);
        set(112, 1845);
        set(214, 182);
        set(215, 219);
        set(216, 41);
        set(218, -53);
        set(602, 87);
        set(751, 0b10); // reheater on
        set(801, 0b1); // filter alarm
        set(802, 1);
        FakeUnit {
            holding: h,
            unit: 1,
            writes: Vec::new(),
            log: Vec::new(),
            mute: false,
            limit: None,
            any_unit: false,
            quiet_others: false,
            sparse: false,
            replies: Vec::new(),
            broken: Vec::new(),
            removed: Vec::new(),
            model_reads: Default::default(),
            unanswered: Vec::new(),
            reads_500: 0,
        }
    }

    fn reads_of(&self, address: u16) -> usize {
        assert_eq!(address, 500, "only address 500 is counted");
        self.reads_500
    }

    /// Answer every request the plugin sent since the last call.
    fn answer(&mut self, h: &mut Harness<Modbus>) {
        loop {
            let mut sent = Vec::new();
            for a in h.take() {
                match a {
                    Action::Send { data, .. } => sent.push(data),
                    Action::Log { message, .. } | Action::Fail { message } => {
                        self.log.push(message)
                    }
                    Action::Reply { call, result } => self.replies.push((call, result)),
                    Action::RemoveEntity { entity } => self.removed.push(entity),
                    _ => {}
                }
            }
            if sent.is_empty() && !self.mute {
                // The model register is read again a few seconds after its first answer.
                if let Some(due) = h.timers.get(&T_IDENTIFY).copied() {
                    h.advance(due - h.now_ms);
                    continue;
                }
            }
            if sent.is_empty() || self.mute {
                return;
            }
            for frame in sent {
                if self.quiet_others && tcp::parse(&frame).is_ok_and(|f| f.unit != self.unit) {
                    continue;
                }
                if self.sparse
                    && !matches!(
                        tcp::parse(&frame).map(|f| pdu::parse_request(f.pdu)),
                        Ok(Ok(ServerRequest::Read { address, count: 1, .. })) if address % 10 == 0
                    )
                {
                    continue;
                }
                let reply = self.reply(&frame);
                h.send(Event::Received {
                    conn: CONN,
                    data: reply,
                });
            }
        }
    }

    fn reply(&mut self, frame: &[u8]) -> Vec<u8> {
        let f = tcp::parse(frame).unwrap();
        let func = pdu::request_function(f.pdu);
        let mut out = [0u8; pdu::MAX_PDU];
        let n = if f.unit != self.unit && !self.any_unit {
            pdu::encode_exception(func, Exception::GATEWAY_TARGET_FAILED, &mut out).unwrap()
        } else {
            if let Ok(ServerRequest::Read { address, count, .. }) = pdu::parse_request(f.pdu)
                && (address..address + count).contains(&500)
            {
                self.reads_500 += 1;
            }
            match pdu::parse_request(f.pdu) {
                Ok(ServerRequest::Read { address, count, .. })
                    if self
                        .unanswered
                        .iter()
                        .any(|b| (address..address + count).contains(b)) =>
                {
                    pdu::encode_exception(func, Exception::GATEWAY_TARGET_FAILED, &mut out).unwrap()
                }
                Ok(ServerRequest::Read { address, count, .. })
                    if self.limit.is_some_and(|l| address + count > l)
                        || self
                            .broken
                            .iter()
                            .any(|b| (address..address + count).contains(b)) =>
                {
                    pdu::encode_exception(func, Exception::ILLEGAL_DATA_ADDRESS, &mut out).unwrap()
                }
                Ok(ServerRequest::Read { address, count, .. }) => {
                    let model = if (address..address + count).contains(&500) {
                        self.model_reads.pop_front()
                    } else {
                        None
                    };
                    let value = |a: u16| match model {
                        Some(v) if a == 500 => v,
                        _ => *self.holding.get(&a).unwrap_or(&0),
                    };
                    pdu::encode_registers(func, (address..address + count).map(value), &mut out)
                        .unwrap()
                }
                Ok(ServerRequest::WriteRegister { address, value }) => {
                    self.writes.push((address, value));
                    self.holding.insert(address, value);
                    pdu::encode_write_ack(func, address, value, &mut out).unwrap()
                }
                Ok(_) => {
                    pdu::encode_exception(func, Exception::ILLEGAL_FUNCTION, &mut out).unwrap()
                }
                Err(e) => pdu::encode_exception(func, e, &mut out).unwrap(),
            }
        };
        let mut frame_out = [0u8; tcp::MAX_FRAME];
        let m = tcp::encode(f.transaction, f.unit, &out[..n], &mut frame_out).unwrap();
        frame_out[..m].to_vec()
    }
}

fn started(config: serde_json::Value) -> Harness<Modbus> {
    let mut h = Harness::<Modbus>::new();
    let actions = h.start(config).to_vec();
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::Connect { port: 502, .. })),
        "{actions:?}"
    );
    h.send(Event::Connected {
        conn: CONN,
        certificate: None,
    });
    h
}

fn text(h: &Harness<Modbus>, key: &str) -> Option<String> {
    match h.state(key) {
        Some(EntityState::Text { value }) => value.clone(),
        _ => None,
    }
}

fn on(h: &Harness<Modbus>, key: &str) -> Option<bool> {
    match h.state(key) {
        Some(EntityState::On { on }) => *on,
        _ => None,
    }
}

#[test]
fn the_systemair_profile_parses_and_plans_few_reads() {
    let p = profile::parse(profile::builtin("systemair-residential").unwrap()).unwrap();
    profile::validate(&p.registers, p.offset).unwrap();
    let blocks = profile::plan(&p.registers, p.offset, p.max_block, p.max_gap);
    assert!(blocks.len() <= 10, "{blocks:#?}");
    assert!(blocks.iter().all(|b| b.count <= p.max_block));
    // Every register is read by exactly one block.
    let mut seen: Vec<usize> = blocks.iter().flat_map(|b| b.members.clone()).collect();
    seen.sort();
    assert_eq!(seen, (0..p.registers.len()).collect::<Vec<_>>());
    // Only the fan level may be written.
    let writable: Vec<&str> = p
        .registers
        .iter()
        .filter(|r| r.writable)
        .map(|r| r.key.as_str())
        .collect();
    assert_eq!(writable, ["fan_level"]);
}

#[test]
fn a_vtc_700_becomes_entities() {
    let mut unit = FakeUnit::vtc700();
    let mut h =
        started(json!({"host": "10.0.0.7", "profile": "systemair-residential", "room": "Pannrum"}));
    unit.answer(&mut h);

    let fan = &h.entities["fan_level"];
    assert_eq!(
        fan.kind,
        Kind::Select {
            options: ["Off", "Low", "Normal", "High", "Auto"]
                .map(String::from)
                .into()
        }
    );
    let device = fan.device.as_ref().unwrap();
    assert_eq!(device.name, "Systemair VTC 700");
    assert_eq!(device.model.as_deref(), Some("VTC 700"));
    assert_eq!(device.sw_version.as_deref(), Some("1.22.3"));
    assert_eq!(device.room.as_deref(), Some("Pannrum"));

    assert_eq!(text(&h, "fan_level").as_deref(), Some("Normal"));
    assert_eq!(h.number("supply_temperature"), Some(18.2));
    assert_eq!(h.number("outdoor_temperature"), Some(-5.3));
    assert_eq!(h.number("supply_fan_speed"), Some(1890.0));
    assert_eq!(h.number("filter_days"), Some(87.0));
    assert_eq!(on(&h, "reheater_on"), Some(true));
    assert_eq!(on(&h, "preheater_on"), Some(false));
    assert_eq!(on(&h, "filter_alarm"), Some(true));
    assert_eq!(on(&h, "fan_alarm"), Some(false));
    assert_eq!(text(&h, "defrost_state").as_deref(), Some("Not defrosting"));
    // A VTC defrosts with 651; VR and VTR units' 671 would never change here.
    assert!(!h.entities.contains_key("defrost_state_vr"));
    assert!(h.entities["supply_fan_output"].diagnostic);
    assert_eq!(h.entities["fan_level"].name, "Systemair VTC 700 fan level");
    assert_eq!(lower_first("CO2 level"), "CO2 level");
    // Polls again later, and picks up changes.
    assert!(h.timers.contains_key(&T_POLL));
    unit.holding.insert(213, 191);
    h.advance(10_000);
    unit.answer(&mut h);
    assert_eq!(h.number("supply_temperature"), Some(19.1));
}

#[test]
fn a_vr_700_shows_its_rotor_set_point_and_airflows() {
    // Values a real VR 700 (firmware 3.5.0) gave in a scan; registers as the manual numbers them.
    let mut unit = FakeUnit::vtc700();
    unit.holding.clear();
    for (reg, v) in [
        (501, 1),
        (502, 3),
        (503, 5),
        (504, 0),
        (101, 2),
        (102, 60),
        (103, 60),
        (104, 105),
        (105, 105),
        (106, 220),
        (107, 220),
        (108, 0),
        (109, 50),
        (110, 50),
        (111, 2580),
        (112, 2220),
        (206, 70),
        (207, 1),
        (208, 120),
        (209, 120),
        (210, 145),
        (211, 170),
        (212, 195),
        (213, 220),
        (214, 185),
        (215, 205),
        (216, 149),
        (217, 187),
        (218, -28),
        (351, 1),
        (352, 1),
        (601, 6),
        (602, 220),
        (651, 0),
        (671, 0),
        (751, 0b10),
        (801, 0b1),
        (802, 1),
    ] {
        unit.holding.insert(reg - 1, v as u16);
    }
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);

    let device = h.entities["fan_level"].device.as_ref().unwrap();
    assert_eq!(device.model.as_deref(), Some("VR 700"));
    assert_eq!(device.sw_version.as_deref(), Some("3.5.0"));
    assert_eq!(
        text(&h, "rotor_state").as_deref(),
        Some("Rotor fault assumed")
    );
    assert_eq!(on(&h, "rotor_relay"), Some(true));
    assert_eq!(on(&h, "rotor_alarm"), Some(false));
    assert_eq!(on(&h, "emergency_thermostat_alarm"), Some(false));
    assert_eq!(on(&h, "filter_alarm"), Some(true));
    assert_eq!(h.number("temperature_setpoint"), Some(12.0));
    assert_eq!(h.number("frost_protection_level"), Some(7.0));
    assert_eq!(h.number("supply_airflow_low"), Some(60.0));
    assert_eq!(h.number("extract_airflow_normal"), Some(105.0));
    assert_eq!(h.number("supply_airflow_high"), Some(220.0));
    assert_eq!(text(&h, "airflow_unit").as_deref(), Some("l/s"));
    assert_eq!(text(&h, "defrost_state_vr").as_deref(), Some("Inactive"));
    assert_eq!(
        h.entities["defrost_state_vr"].name,
        "Systemair VR 700 defrosting"
    );
    assert!(!h.entities.contains_key("defrost_state"));
    assert_eq!(h.number("outdoor_temperature"), Some(-2.8));
    // The rotor alarm and the emergency thermostat are their own bits of 801.
    unit.holding.insert(800, 0b1000_1001);
    h.advance(10_000);
    unit.answer(&mut h);
    assert_eq!(on(&h, "rotor_alarm"), Some(true));
    assert_eq!(on(&h, "emergency_thermostat_alarm"), Some(true));
    assert_eq!(on(&h, "fan_alarm"), Some(false));
    // Still read-only apart from the fan level.
    assert!(unit.writes.is_empty());
}

#[test]
fn a_vtc_has_no_rotor_and_a_vr_drops_the_vtc_defrosting() {
    // A VTC has a counterflow exchanger: no rotor entities, and its own defrosting register.
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    for key in [
        "rotor_state",
        "rotor_relay",
        "rotor_alarm",
        "defrost_state_vr",
    ] {
        assert!(!h.entities.contains_key(key), "{key}");
    }
    assert!(h.entities.contains_key("defrost_state"));
    assert!(unit.removed.contains(&"rotor_state".to_string()));

    // A VR removes the VTC defrosting an earlier version made for every unit, before it adds
    // its own, so the new entity can take the old id.
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(500, 1); // VR 700
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    let mut order = Vec::new();
    loop {
        let mut sent = Vec::new();
        for a in h.take() {
            match a {
                Action::Send { data, .. } => sent.push(data),
                Action::RemoveEntity { entity } => order.push(format!("-{entity}")),
                Action::AddEntity { entity } => order.push(format!("+{}", entity.key)),
                _ => {}
            }
        }
        if sent.is_empty() {
            if let Some(due) = h.timers.get(&T_IDENTIFY).copied() {
                h.advance(due - h.now_ms);
                continue;
            }
            break;
        }
        for frame in sent {
            let reply = unit.reply(&frame);
            h.send(Event::Received {
                conn: CONN,
                data: reply,
            });
        }
    }
    let removed = order.iter().position(|a| a == "-defrost_state").unwrap();
    let added = order.iter().position(|a| a == "+defrost_state_vr").unwrap();
    assert!(removed < added, "{order:?}");
    assert!(!order.contains(&"+defrost_state".to_string()));
    assert!(order.contains(&"+rotor_state".to_string()));
}

#[test]
fn a_model_read_that_fails_is_tried_again_and_then_adds_the_models_registers() {
    let mut unit = FakeUnit::vtc700();
    unit.broken = vec![500]; // register 501, the model
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    // The entities every model has are there and polled; nothing was removed.
    assert_eq!(h.number("supply_temperature"), Some(18.2));
    assert!(!h.entities.contains_key("defrost_state"));
    assert!(unit.removed.is_empty(), "{:?}", unit.removed);
    let warned = |unit: &FakeUnit| {
        unit.log
            .iter()
            .filter(|l| l.contains("could not read the model register"))
            .count()
    };
    assert_eq!(warned(&unit), 1);

    // Still failing next cycle: tried again, logged once.
    h.advance(10_000);
    unit.answer(&mut h);
    assert_eq!(warned(&unit), 1);
    assert!(!h.entities.contains_key("defrost_state"));

    // It answers, once: not trusted yet. The next cycle reads the same, so the VTC's
    // registers come, the rotor's are removed, and polling goes on.
    unit.broken.clear();
    unit.holding.insert(650, 1);
    h.advance(10_000);
    unit.answer(&mut h);
    assert!(!h.entities.contains_key("defrost_state"));
    h.advance(10_000);
    unit.answer(&mut h);
    assert!(h.entities.contains_key("defrost_state"));
    // Named like the entities that came before the model was known.
    let prefix = |key: &str| h.entities[key].name.split(' ').next().map(str::to_string);
    assert_eq!(prefix("defrost_state"), prefix("supply_temperature"));
    assert!(unit.removed.contains(&"rotor_state".to_string()));
    assert_eq!(
        h.entities["defrost_state"]
            .device
            .as_ref()
            .unwrap()
            .model
            .as_deref(),
        Some("VTC 700")
    );
    h.advance(10_000);
    unit.answer(&mut h);
    assert!(text(&h, "defrost_state").is_some());
    assert_eq!(h.number("supply_temperature"), Some(18.2));
}

#[test]
fn the_second_model_reading_comes_seconds_later_not_at_once() {
    // A unit that answers 0 (a VR 400) for a moment at boot: a second read right away would
    // say 0 again, one seconds later says what it is.
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(500, 5);
    unit.model_reads = [0].into();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    // The first read: nothing is added yet, and the second read waits.
    let first = h.take();
    for frame in first.iter().filter_map(|a| match a {
        Action::Send { data, .. } => Some(data.clone()),
        _ => None,
    }) {
        let reply = unit.reply(&frame);
        h.send(Event::Received {
            conn: CONN,
            data: reply,
        });
    }
    assert!(h.entities.is_empty());
    assert!(
        !h.actions.iter().any(|a| matches!(a, Action::Send { .. })),
        "read again at once: {:?}",
        h.actions
    );
    assert!(h.timers.contains_key(&T_IDENTIFY));
    // Seconds later: 5, and 5 again. A VTC 700, and nothing of the VR 400's.
    unit.answer(&mut h);
    assert!(h.entities.contains_key("defrost_state"));
    assert!(!h.entities.contains_key("rotor_state"));
    assert!(
        !unit.log.iter().any(|l| l.contains("VR 400")),
        "{:?}",
        unit.log
    );
}

#[test]
fn a_model_register_that_never_answers_is_logged_once_and_tried_less_often() {
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(500, 5);
    unit.unanswered.push(500);
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    assert!(h.entities.contains_key("supply_temperature"));
    let mut reads = 0;
    for _ in 0..12 {
        h.advance(10_000);
        let before = unit.reads_of(500);
        unit.answer(&mut h);
        reads += unit.reads_of(500) - before;
    }
    assert!(reads <= 5, "read {reads} times in 12 cycles");
    let warned = unit
        .log
        .iter()
        .filter(|l| l.contains("model register"))
        .count();
    assert_eq!(warned, 1, "{:?}", unit.log);
    assert!(
        !unit.log.iter().any(|l| l.contains("does not answer")),
        "{:?}",
        unit.log
    );
}

#[test]
fn a_model_counts_only_when_it_reads_the_same_twice() {
    // A unit that answers zeros for a moment at start: 0 is a VR 400 in the profile.
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(500, 5);
    unit.model_reads = [0].into();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    // 0 then 5 then 5: a VTC 700, and nothing of the VR 400's was added or removed for it.
    assert!(h.entities.contains_key("defrost_state"));
    assert!(!h.entities.contains_key("rotor_state"));
    assert!(
        !unit.log.iter().any(|l| l.contains("VR 400")),
        "{:?}",
        unit.log
    );
}

#[test]
fn choosing_a_fan_level_writes_register_101_and_reads_it_back() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    h.send(Event::Command {
        entity: "fan_level".into(),
        command: Command::SelectOption {
            option: "High".into(),
        },
    });
    unit.answer(&mut h);
    // Register 101 is protocol address 100; nothing else was written (no EEPROM store).
    assert_eq!(unit.writes, [(100, 3)]);
    assert_eq!(text(&h, "fan_level").as_deref(), Some("High"));
}

#[test]
fn read_only_and_unknown_options_write_nothing() {
    let mut unit = FakeUnit::vtc700();
    let mut h =
        started(json!({"host": "10.0.0.7", "profile": "systemair-residential", "read_only": true}));
    unit.answer(&mut h);
    h.send(Event::Command {
        entity: "fan_level".into(),
        command: Command::SelectOption {
            option: "High".into(),
        },
    });
    unit.answer(&mut h);
    assert!(unit.writes.is_empty());
    assert!(
        unit.log.iter().any(|m| m.contains("read_only")),
        "{:?}",
        unit.log
    );
}

#[test]
fn a_wrong_unit_address_explains_itself_and_keeps_trying() {
    let mut unit = FakeUnit::vtc700();
    unit.unit = 2;
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    let msgs = unit.log.join("\n");
    assert!(msgs.contains("no answer from that unit"), "{msgs}");
    // One line for the whole unit, not one per read.
    assert_eq!(msgs.matches("does not answer").count(), 1, "{msgs}");
    // Entities still appear (unavailable), and a later poll recovers once fixed.
    assert!(h.entities.contains_key("fan_level"));
    assert_eq!(h.state("fan_level"), None);
    unit.unit = 1;
    h.advance(10_000);
    unit.answer(&mut h);
    assert_eq!(text(&h, "fan_level").as_deref(), Some("Normal"));
    assert!(
        unit.log.iter().any(|m| m == "unit 1 answers again"),
        "{:?}",
        unit.log
    );
}

#[test]
fn silence_times_out_and_reconnects() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    unit.mute = true;
    h.advance(10_000);
    h.take();
    // Three unanswered requests in a row: give up on the connection.
    h.advance(3 * 2_000);
    let actions = h.take();
    assert!(
        actions.contains(&Action::Close { conn: CONN }),
        "{actions:?}"
    );
    assert_eq!(h.state("supply_temperature"), None);
    h.advance(1_000);
    assert!(h.take().iter().any(|a| matches!(a, Action::Connect { .. })));
}

#[test]
fn inline_registers_work_without_a_profile() {
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(40007, 0xFFE7); // -25 → -2.5 °C
    unit.holding.insert(40010, 0x0001);
    unit.holding.insert(40011, 0x86A0); // 100 000 as u32
    let mut h = started(json!({
        "host": "10.0.0.7",
        "name": "Heat pump",
        "register": [
            {"key": "flow", "name": "Flow temperature", "register": 40007, "type": "i16",
             "scale": 0.1, "unit": "°C", "device_class": "temperature"},
            {"key": "energy", "name": "Energy", "register": 40010, "type": "u32",
             "scale": 0.01, "unit": "kWh", "device_class": "energy",
             "state_class": "total_increasing"}
        ]
    }));
    unit.answer(&mut h);
    assert_eq!(h.number("flow"), Some(-2.5));
    assert_eq!(h.number("energy"), Some(1000.0));
    assert_eq!(
        h.entities["flow"].device.as_ref().unwrap().name,
        "Heat pump"
    );
}

#[test]
fn mistakes_in_the_config_are_explained() {
    let fails = |config: serde_json::Value| {
        let mut h = Harness::<Modbus>::new();
        h.start(config);
        h.messages().join("\n")
    };
    let m = fails(json!({"host": "x", "profile": "nibe"}));
    assert!(m.contains("systemair-residential"), "{m}");
    // Only a host is fine: there is nothing to read yet, but the device can be explored.
    let mut h = Harness::<Modbus>::new();
    h.start(json!({"host": "x"}));
    assert!(!h.actions.iter().any(|a| matches!(a, Action::Fail { .. })));
    let m = h.messages().join("\n");
    assert!(
        m.contains("nothing to read") && m.contains("modbus.scan"),
        "{m}"
    );
    let m = fails(json!({"host": "x", "unit": 300, "profile": "systemair-residential"}));
    assert!(m.contains("`unit`"), "{m}");
    let writable_number = fails(json!({"host": "x", "register": [
        {"key": "sp", "name": "Setpoint", "register": 1, "writable": true}]}));
    assert!(
        writable_number.contains("only registers with `values`"),
        "{writable_number}"
    );
    let eeprom = fails(json!({"host": "x", "register": [
        {"key": "mode", "name": "Mode", "register": 1, "writable": true, "persistent": true,
         "values": {"0": "A", "1": "B"}}]}));
    assert!(eeprom.contains("allow_persistent_writes"), "{eeprom}");
    let dup = fails(json!({"host": "x", "register": [
        {"key": "a", "name": "A", "register": 1}, {"key": "a", "name": "B", "register": 2}]}));
    assert!(dup.contains("used twice"), "{dup}");
}

fn call(
    h: &mut Harness<Modbus>,
    unit: &mut FakeUnit,
    id: u32,
    service: &str,
    data: serde_json::Value,
) {
    h.send(Event::Call {
        call: id,
        service: service.into(),
        data,
    });
    unit.answer(h);
}

fn reply(unit: &FakeUnit, id: u32) -> Result<serde_json::Value, String> {
    unit.replies
        .iter()
        .find(|(c, _)| *c == id)
        .map(|(_, r)| r.clone())
        .unwrap_or_else(|| panic!("no reply to call {id}: {:?}", unit.replies))
}

#[test]
fn find_lists_the_units_behind_a_gateway() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    call(&mut h, &mut unit, 1, "find", json!({"last": 4}));
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["found"], json!([{"unit": 1, "value": 0}]), "{r}");
    assert_eq!(r["tries"], 4);
    assert!(r.get("hint").is_none(), "{r}");
    // The gateway's "target failed" for units 2–4 is not a reason to reconnect.
    assert!(!h.actions.iter().any(|a| matches!(a, Action::Close { .. })));

    // Nothing behind the gateway: a hint about the wiring and the speed.
    call(
        &mut h,
        &mut unit,
        2,
        "find",
        json!({"first": 10, "last": 12}),
    );
    let r = reply(&unit, 2).unwrap();
    assert_eq!(r["found"], json!([]));
    assert!(r["hint"].as_str().unwrap().contains("swap them"), "{r}");

    // A device that answers on every address is not a gateway.
    unit.any_unit = true;
    call(&mut h, &mut unit, 3, "find", json!({"first": 1, "last": 3}));
    let r = reply(&unit, 3).unwrap();
    assert_eq!(r["found"].as_array().unwrap().len(), 3);
    assert!(
        r["hint"]
            .as_str()
            .unwrap()
            .contains("ignores the unit address"),
        "{r}"
    );

    // Polling went on, and goes on.
    assert_eq!(h.number("supply_temperature"), Some(18.2));
    unit.holding.insert(213, 191);
    h.advance(10_000);
    unit.answer(&mut h);
    assert_eq!(h.number("supply_temperature"), Some(19.1));

    let bad = |data: serde_json::Value| {
        let mut unit = FakeUnit::vtc700();
        let mut h = started(json!({"host": "10.0.0.7"}));
        call(&mut h, &mut unit, 9, "find", data);
        reply(&unit, 9).unwrap_err()
    };
    assert!(bad(json!({"last": 300})).contains("1–247"));
    assert!(bad(json!({"first": 5, "last": 2})).contains("before"));
}

#[test]
fn find_over_a_silent_line_times_out_without_reconnecting() {
    let mut unit = FakeUnit::vtc700();
    unit.mute = true;
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(&mut h, &mut unit, 1, "find", json!({"first": 1, "last": 3}));
    for _ in 0..3 {
        h.advance(2_000);
        unit.answer(&mut h);
    }
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["found"], json!([]));
    assert_eq!(r["tries"], 3);
    assert!(r["hint"].as_str().unwrap().contains("2000 ms"), "{r}");
    assert!(!h.actions.iter().any(|a| matches!(a, Action::Close { .. })));
}

#[test]
fn scan_reads_a_range_and_says_what_changed() {
    let mut unit = FakeUnit::vtc700();
    unit.limit = Some(100);
    unit.holding.insert(5, 42);
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(
        &mut h,
        &mut unit,
        1,
        "scan",
        json!({"first": 0, "last": 119}),
    );
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["found"], 100, "{r}");
    assert_eq!(r["table"], "holding");
    assert_eq!(r["unit"], 1);
    assert_eq!(r["device"], "10.0.0.7:502");
    let regs = r["registers"].as_array().unwrap();
    assert_eq!(
        regs[5],
        json!({"address": 5, "value": 42, "signed": 42, "hex": "0x002A"})
    );
    // 0–49 and 50–99 answer; 100–119 is refused, then its pieces of 8, 8 and 4, then each
    // of its 20 registers on its own: 2 + 1 + 3 + 20.
    assert_eq!(r["requests"], 26, "{r}");
    assert!(r.get("changed").is_none());

    // Change something on the device, scan again: the difference is listed.
    unit.holding.insert(5, 43);
    call(
        &mut h,
        &mut unit,
        2,
        "scan",
        json!({"first": 0, "last": 119}),
    );
    let r = reply(&unit, 2).unwrap();
    assert_eq!(
        r["changed"],
        json!([{"address": 5, "before": 42, "after": 43}]),
        "{r}"
    );

    // Another unit that isn't there: the scan gives up quickly, with advice.
    call(
        &mut h,
        &mut unit,
        3,
        "scan",
        json!({"unit": 7, "last": 199}),
    );
    let r = reply(&unit, 3).unwrap();
    assert!(r["failed"].as_str().unwrap().contains("wiring"), "{r}");
    assert_eq!(r["unit"], 7);
}

#[test]
fn one_survey_at_a_time_and_none_without_a_connection() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "name": "Ventilation"}));
    h.send(Event::Call {
        call: 1,
        service: "scan".into(),
        data: json!({}),
    });
    // Not answered yet: a second call is turned away.
    call(&mut h, &mut unit, 2, "find", json!({}));
    let e = reply(&unit, 2).unwrap_err();
    assert!(e.contains("already running on Ventilation"), "{e}");
    // Losing the connection ends the scan with an error instead of silence.
    let mut h = started(json!({"host": "10.0.0.7"}));
    h.send(Event::Call {
        call: 5,
        service: "scan".into(),
        data: json!({}),
    });
    h.send(Event::Closed {
        conn: CONN,
        error: None,
    });
    unit.answer(&mut h);
    let e = reply(&unit, 5).unwrap_err();
    assert!(e.contains("lost the connection"), "{e}");
    call(&mut h, &mut unit, 6, "scan", json!({}));
    assert!(reply(&unit, 6).unwrap_err().contains("not connected"));
}

#[test]
fn polling_goes_on_during_a_long_find() {
    let mut unit = FakeUnit::vtc700();
    unit.quiet_others = true;
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    // Units 2–20 don't answer: 19 timeouts of 2 s, several poll intervals.
    call(&mut h, &mut unit, 1, "find", json!({"last": 20}));
    let cycles = h.plugin.cycles;
    unit.holding.insert(213, 191);
    for _ in 0..20 {
        h.advance(2_000);
        unit.answer(&mut h);
    }
    // Each read of the cycle now waits behind a 2 s survey timeout, so a cycle takes about 20 s
    // plus the 10 s pause; before the fix there were none until the find ended.
    assert!(
        h.plugin.cycles >= cycles + 2,
        "{} → {}",
        cycles,
        h.plugin.cycles
    );
    assert_eq!(h.number("supply_temperature"), Some(19.1));
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["found"], json!([{"unit": 1, "value": 0}]), "{r}");
    assert_eq!(r["tries"], 20);
}

#[test]
fn a_find_that_could_outlast_the_call_is_refused() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7", "timeout_ms": 10_000}));
    call(&mut h, &mut unit, 1, "find", json!({}));
    let e = reply(&unit, 1).unwrap_err();
    assert!(
        e.contains("42 minutes") && e.contains("up to 150 units"),
        "{e}"
    );
    // A narrower one is fine.
    call(&mut h, &mut unit, 2, "find", json!({"last": 100}));
    assert!(reply(&unit, 2).is_ok());
}

#[test]
fn a_narrower_scan_compares_only_what_both_read() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(&mut h, &mut unit, 1, "scan", json!({"last": 199}));
    unit.holding.insert(5, 9);
    call(&mut h, &mut unit, 2, "scan", json!({"first": 3, "last": 7}));
    let r = reply(&unit, 2).unwrap();
    assert_eq!(
        r["changed"],
        json!([{"address": 5, "before": 0, "after": 9}]),
        "{r}"
    );
    // And the wide scan after it still knows the rest: only register 120 changed since.
    unit.holding.insert(120, 1);
    call(&mut h, &mut unit, 3, "scan", json!({"last": 199}));
    let r = reply(&unit, 3).unwrap();
    assert_eq!(
        r["changed"],
        json!([{"address": 120, "before": 0, "after": 1}]),
        "{r}"
    );
}

#[test]
fn a_wider_scan_compares_only_what_both_read() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(
        &mut h,
        &mut unit,
        1,
        "scan",
        json!({"first": 0, "last": 49}),
    );
    unit.holding.insert(5, 9);
    call(
        &mut h,
        &mut unit,
        2,
        "scan",
        json!({"first": 0, "last": 199}),
    );
    let r = reply(&unit, 2).unwrap();
    assert_eq!(
        r["changed"],
        json!([{"address": 5, "before": 0, "after": 9}]),
        "{r}"
    );
    // Two scans side by side count as covered together; a scan that overlaps nothing read
    // before has nothing to compare.
    call(
        &mut h,
        &mut unit,
        3,
        "scan",
        json!({"first": 300, "last": 320}),
    );
    let r = reply(&unit, 3).unwrap();
    assert!(r.get("changed").is_none(), "{r}");
    unit.holding.insert(310, 4);
    call(
        &mut h,
        &mut unit,
        4,
        "scan",
        json!({"first": 150, "last": 349}),
    );
    let r = reply(&unit, 4).unwrap();
    assert_eq!(
        r["changed"],
        json!([{"address": 310, "before": 0, "after": 4}]),
        "{r}"
    );
}

#[test]
fn a_find_counts_the_polling_in_between() {
    let mut unit = FakeUnit::vtc700();
    // 247 units × (4 s + a poll read of 4 s) is 33 minutes.
    let mut h = started(
        json!({"host": "10.0.0.7", "profile": "systemair-residential",
                               "timeout_ms": 4_000}),
    );
    unit.answer(&mut h);
    call(&mut h, &mut unit, 1, "find", json!({}));
    let e = reply(&unit, 1).unwrap_err();
    assert!(
        e.contains("33 minutes") && e.contains("up to 187 units"),
        "{e}"
    );
}

#[test]
fn a_find_with_the_wrong_unit_set_is_not_ended_by_reconnecting() {
    // The config says unit 9; the device is unit 1, and the gateway is quiet about the rest:
    // the polls time out, which is why the user searches.
    let mut unit = FakeUnit::vtc700();
    unit.quiet_others = true;
    let mut h = started(json!({"host": "10.0.0.7", "unit": 9,
                               "profile": "systemair-residential"}));
    unit.answer(&mut h);
    call(&mut h, &mut unit, 1, "find", json!({"last": 10}));
    for _ in 0..40 {
        h.advance(2_000);
        unit.answer(&mut h);
    }
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["found"], json!([{"unit": 1, "value": 0}]), "{r}");
    assert!(!h.actions.iter().any(|a| matches!(a, Action::Close { .. })));
    // Afterwards, silence reconnects again as before.
    for _ in 0..4 {
        h.advance(2_000);
        unit.answer(&mut h);
    }
    assert!(
        unit.log.iter().any(|m| m.contains("reconnecting")),
        "{:?}",
        unit.log
    );
}

#[test]
fn a_scan_reads_at_most_ten_thousand_registers() {
    let mut unit = FakeUnit::vtc700();
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(
        &mut h,
        &mut unit,
        1,
        "scan",
        json!({"first": 0, "last": 20_000}),
    );
    let e = reply(&unit, 1).unwrap_err();
    assert!(
        e.contains("20001 registers") && e.contains("at most 10000"),
        "{e}"
    );
}

#[test]
fn a_slow_scan_answers_at_the_deadline_with_what_it_has() {
    // Answers only every tenth register, read on its own, and is silent otherwise: the silent
    // runs never reach the scan's give-up count, so only the deadline ends it in time.
    let mut unit = FakeUnit::vtc700();
    unit.sparse = true;
    let mut h = started(json!({"host": "10.0.0.7", "timeout_ms": 30_000}));
    call(&mut h, &mut unit, 1, "scan", json!({"last": 1999}));
    for _ in 0..60 {
        h.advance(30_000);
        unit.answer(&mut h);
    }
    let r = reply(&unit, 1).unwrap();
    let why = r["failed"].as_str().unwrap();
    assert!(
        why.contains("after 25 minutes") && why.contains("first: "),
        "{r}"
    );
    assert!(r["found"].as_u64().unwrap() > 0, "{r}");
    assert!(r["seconds"].as_f64().unwrap() <= 25.0 * 60.0 + 30.0, "{r}");
    // A stopped scan isn't kept as the range's values, and the plugin is free again.
    unit.sparse = false;
    call(&mut h, &mut unit, 2, "scan", json!({"last": 9}));
    let r = reply(&unit, 2).unwrap();
    assert!(r.get("changed").is_none(), "{r}");
}

#[test]
fn a_read_of_a_stopped_scan_does_not_count_for_the_next() {
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(1000, 77);
    let mut h = started(json!({"host": "10.0.0.7"}));
    h.take();
    h.send(Event::Call {
        call: 1,
        service: "scan".into(),
        data: json!({"last": 1999}),
    });
    // The first read (0–49) is in flight when the deadline stops the scan.
    let frames: Vec<Vec<u8>> = h
        .take()
        .into_iter()
        .filter_map(|a| match a {
            Action::Send { data, .. } => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1);
    h.send(Event::Timer { id: T_DEADLINE });
    h.send(Event::Call {
        call: 2,
        service: "scan".into(),
        data: json!({"first": 1000, "last": 1009}),
    });
    unit.answer(&mut h);
    let r = reply(&unit, 1).unwrap();
    assert!(r["failed"].as_str().unwrap().contains("first: 0"), "{r}");
    // The old read's answer arrives now: dropped, and the new scan reads its own range.
    let late = unit.reply(&frames[0]);
    h.send(Event::Received {
        conn: CONN,
        data: late,
    });
    unit.answer(&mut h);
    let r = reply(&unit, 2).unwrap();
    assert_eq!(r["registers"][0]["address"], 1000, "{r}");
    assert_eq!(r["registers"][0]["value"], 77, "{r}");
}

#[test]
fn with_an_offset_a_scan_also_gives_register_numbers() {
    // A manual that numbers registers from 1: register N is protocol address N − 1.
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(5, 42);
    let mut h = started(json!({"host": "10.0.0.7", "offset": -1}));
    call(&mut h, &mut unit, 1, "scan", json!({"first": 0, "last": 9}));
    let r = reply(&unit, 1).unwrap();
    assert_eq!(r["offset"], -1);
    assert_eq!(r["registers"][5]["address"], 5);
    assert_eq!(r["registers"][5]["register"], 6, "{r}");
    // Without an offset the two are the same, and only `address` is given.
    let mut h = started(json!({"host": "10.0.0.7"}));
    call(&mut h, &mut unit, 2, "scan", json!({"first": 0, "last": 9}));
    let r = reply(&unit, 2).unwrap();
    assert!(r["registers"][5].get("register").is_none(), "{r}");
}

#[test]
fn a_model_learned_just_before_the_connection_drops_still_brings_its_registers() {
    let mut unit = FakeUnit::vtc700();
    unit.holding.insert(500, 5);
    unit.unanswered.push(500);
    let mut h = started(json!({"host": "10.0.0.7", "profile": "systemair-residential"}));
    unit.answer(&mut h);
    assert!(!h.entities.contains_key("defrost_state"));
    // The model register answers from now on. Answer request by request, and drop the
    // connection right after its second answer, before the version reads.
    unit.unanswered.clear();
    let start = unit.reads_500;
    let mut dropped = false;
    for _ in 0..8 {
        h.advance(10_000);
        loop {
            let sent: Vec<Vec<u8>> = h
                .take()
                .into_iter()
                .filter_map(|a| match a {
                    Action::Send { data, .. } => Some(data),
                    _ => None,
                })
                .collect();
            if sent.is_empty() {
                break;
            }
            for frame in sent {
                let reply = unit.reply(&frame);
                h.send(Event::Received {
                    conn: CONN,
                    data: reply,
                });
                if unit.reads_500 - start == 2 {
                    h.send(Event::Closed {
                        conn: CONN,
                        error: None,
                    });
                    dropped = true;
                    break;
                }
            }
            if dropped {
                break;
            }
        }
        if dropped {
            break;
        }
    }
    assert!(dropped, "the model register was never read twice");
    h.send(Event::Connected {
        conn: CONN,
        certificate: None,
    });
    unit.answer(&mut h);
    assert!(h.entities.contains_key("defrost_state"));
}
