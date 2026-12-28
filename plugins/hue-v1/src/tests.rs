#![allow(clippy::unwrap_used)]

use enbygg_plugin::entity::{Command, EntityState, Kind};
use enbygg_plugin::testing::Harness;
use enbygg_plugin::{Action, ErrorKind, Event, HttpRequest, NetError, Response};
use serde_json::{Value, json};

use crate::HueV1;

type H = Harness<HueV1>;

const BASE: &str = "http://192.168.1.207/api/app-key";
const LAMP: &str = "l-00178801000a0b01-0b";
const LAMP2: &str = "l-00178801000a0b02-0b";
const MOTION: &str = "s-00178801021234ab-02-0406";
const TEMP: &str = "s-00178801021234ab-02-0402";
const LUX: &str = "s-00178801021234ab-02-0400";
const BATTERY: &str = "b-00178801021234ab";

/// HTTP requests since `from`: (request id, request).
fn http(h: &H, from: &mut usize) -> Vec<(u32, HttpRequest)> {
    let out = h.actions[*from..]
        .iter()
        .filter_map(|a| match a {
            Action::Http { request, http } => Some((*request, http.clone())),
            _ => None,
        })
        .collect();
    *from = h.actions.len();
    out
}

fn reply(h: &mut H, request: u32, body: &Value) {
    h.send(Event::Response {
        request,
        result: Ok(Response {
            status: 200,
            body: body.to_string(),
            certificate: None,
        }),
    });
}

/// `GET /api/<key>/lights` as a round bridge (BSB001, API 1.16.0) answers it, with the first
/// lamp switched on.
fn lights() -> Value {
    json!({
        "1": {"state": {"on": true, "bri": 127, "hue": 14910, "sat": 144, "effect": "none",
                        "xy": [0.4596, 0.4105], "ct": 370, "alert": "none", "colormode": "ct",
                        "reachable": true},
              "type": "Extended color light", "name": "Golvlampa", "modelid": "LCT001",
              "manufacturername": "Philips", "uniqueid": "00:17:88:01:00:0a:0b:01-0b",
              "swversion": "5.5.1.9663"},
        "2": {"state": {"on": false, "bri": 0, "hue": 0, "sat": 0, "effect": "none",
                        "xy": [0.0, 0.0], "ct": 0, "alert": "none", "colormode": "hs",
                        "reachable": false},
              "type": "Extended color light", "name": "Taklampa", "modelid": "LCT001",
              "manufacturername": "Philips", "uniqueid": "00:17:88:01:00:0a:0b:02-0b",
              "swversion": "5.5.1.9663"}
    })
}

/// The Daylight sensor every bridge has, and a motion sensor with temperature and light level.
fn sensors() -> Value {
    json!({
        "1": {"state": {"daylight": false, "lastupdated": "2026-12-26T15:10:00"},
              "config": {"on": true, "configured": true, "sunriseoffset": 30, "sunsetoffset": -30},
              "name": "Daylight", "type": "Daylight", "modelid": "PHDL00",
              "manufacturername": "Philips", "swversion": "1.0"},
        "2": {"state": {"presence": false, "lastupdated": "2026-12-26T15:00:00"},
              "config": {"on": true, "battery": 81, "reachable": true},
              "name": "Hallsensor", "type": "ZLLPresence", "modelid": "SML001",
              "manufacturername": "Philips", "swversion": "6.1.0.18912",
              "uniqueid": "00:17:88:01:02:12:34:ab-02-0406"},
        "3": {"state": {"temperature": 2137, "lastupdated": "2026-12-26T15:00:00"},
              "config": {"on": true, "battery": 81, "reachable": true},
              "name": "Hue temperature sensor 1", "type": "ZLLTemperature", "modelid": "SML001",
              "manufacturername": "Philips", "uniqueid": "00:17:88:01:02:12:34:ab-02-0402"},
        "4": {"state": {"lightlevel": 20001, "dark": false, "daylight": false,
                        "lastupdated": "2026-12-26T15:00:00"},
              "config": {"on": true, "battery": 81, "reachable": true},
              "name": "Hue ambient light sensor 1", "type": "ZLLLightLevel", "modelid": "SML001",
              "manufacturername": "Philips", "uniqueid": "00:17:88:01:02:12:34:ab-02-0400"}
    })
}

fn groups() -> Value {
    json!({"1": {"name": "Vardagsrum", "lights": ["1", "2"], "type": "Room",
                 "class": "Living room", "state": {"all_on": false, "any_on": true},
                 "action": {"on": true, "bri": 127}}})
}

/// Answer one poll: lights, sensors and, when asked for, rooms.
fn poll(h: &mut H, seen: &mut usize, lights: &Value, sensors: &Value) {
    let (id, r) = http(h, seen).remove(0);
    assert_eq!(
        (r.method.as_str(), r.url.as_str()),
        ("GET", &*format!("{BASE}/lights"))
    );
    reply(h, id, lights);
    let (id, r) = http(h, seen).remove(0);
    assert_eq!(r.url, format!("{BASE}/sensors"));
    reply(h, id, sensors);
    if let Some((id, r)) = http(h, seen).first().cloned() {
        assert_eq!(r.url, format!("{BASE}/groups"));
        reply(h, id, &groups());
    }
}

fn running() -> (H, usize) {
    let mut h = H::new();
    h.stored = Some(json!({"key": "app-key"}));
    h.start(json!({"host": "192.168.1.207"}));
    let mut seen = 0;
    poll(&mut h, &mut seen, &lights(), &sensors());
    (h, seen)
}

#[test]
fn pairs_with_the_link_button() {
    let mut h = H::new();
    h.start(json!({"host": "192.168.1.207"}));
    let mut seen = 0;
    let (id, r) = http(&h, &mut seen).remove(0);
    assert_eq!(
        (r.method.as_str(), r.url.as_str()),
        ("POST", "http://192.168.1.207/api")
    );
    assert!(r.tls.is_none(), "the round bridge has no HTTPS");
    let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
    assert_eq!(body, json!({"devicetype": "enbygg#enbygg"}));
    let not_yet =
        json!([{"error": {"type": 101, "address": "", "description": "link button not pressed"}}]);
    reply(&mut h, id, &not_yet);
    h.advance(2_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &not_yet);
    let asks = h
        .messages()
        .iter()
        .filter(|m| m.contains("press the round link button"))
        .count();
    assert_eq!(asks, 1, "asked once");
    h.advance(2_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &json!([{"success": {"username": "new-key"}}]));
    assert_eq!(h.stored, Some(json!({"key": "new-key"})));
    let (_, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.url, "http://192.168.1.207/api/new-key/lights");
}

#[test]
fn a_key_that_does_not_fit_a_url_is_refused() {
    let mut h = H::new();
    h.stored = Some(json!({"key": "../config"}));
    h.start(json!({"host": "192.168.1.207"}));
    let mut seen = 0;
    let (_, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.method, "POST", "a bad saved key pairs again");

    let mut h = H::new();
    h.start(json!({"host": "192.168.1.207", "key": "a/b"}));
    assert!(h.messages().iter().any(|m| m.contains("`key` must be")));
    assert!(!h.actions.iter().any(|a| matches!(a, Action::Http { .. })));
}

#[test]
fn lights_sensors_and_rooms_become_entities() {
    let (h, _) = running();
    let lamp = &h.entities[LAMP];
    assert_eq!(lamp.name, "Golvlampa");
    assert_eq!(
        lamp.kind,
        Kind::Light {
            brightness: true,
            color_temp_kelvin: Some((2000, 6536))
        }
    );
    let dev = lamp.device.as_ref().unwrap();
    assert_eq!(dev.room.as_deref(), Some("Vardagsrum"));
    assert_eq!(dev.model.as_deref(), Some("LCT001"));
    assert_eq!(
        h.state(LAMP),
        Some(&EntityState::Light {
            on: Some(true),
            brightness: Some(128),
            color_temp_kelvin: Some(2703)
        })
    );
    assert_eq!(h.state(LAMP2), None, "not reachable");

    assert_eq!(h.entities[MOTION].name, "Hallsensor Motion");
    assert_eq!(h.entities[TEMP].name, "Hallsensor Temperature");
    assert_eq!(h.entities[BATTERY].name, "Hallsensor Battery");
    assert_eq!(h.state(MOTION), Some(&EntityState::On { on: Some(false) }));
    assert_eq!(h.number(TEMP), Some(21.37));
    assert_eq!(h.number(LUX), Some(100.0));
    assert_eq!(h.number(BATTERY), Some(81.0));
    assert!(
        !h.entities.values().any(|e| e.name.contains("Daylight")),
        "the bridge's own sensor is not a device"
    );
    assert_eq!(h.entities.len(), 6);
    assert!(
        h.messages()
            .iter()
            .any(|m| m.contains("connected, 6 entities"))
    );
}

#[test]
fn polls_publish_only_what_changed_and_rooms_are_read_less_often() {
    let (mut h, _) = running();
    assert!(h.timers.contains_key(&1), "polls again");
    h.take();
    let mut seen = 0;
    h.advance(5_000);
    let mut s = sensors();
    s["2"]["state"] = json!({"presence": true, "lastupdated": "2026-12-26T15:20:00"});
    // Two requests, no rooms.
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &lights());
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &s);
    assert!(
        http(&h, &mut seen).is_empty(),
        "rooms are not read every poll"
    );
    let updates: Vec<&String> = h
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Update { entity, .. } => Some(entity),
            _ => None,
        })
        .collect();
    assert_eq!(updates, vec![MOTION]);
    assert_eq!(h.state(MOTION), Some(&EntityState::On { on: Some(true) }));
    // Ten more polls, then rooms again on the twelfth since they were read.
    for _ in 0..10 {
        h.advance(5_000);
        poll(&mut h, &mut seen, &lights(), &s);
    }
    h.advance(5_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &lights());
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &s);
    let (_, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.url, format!("{BASE}/groups"));
}

#[test]
fn commands_go_to_the_lights_state() {
    let (mut h, mut seen) = running();
    h.send(Event::Command {
        entity: LAMP.into(),
        command: Command::TurnOn {
            brightness: Some(255),
            color_temp_kelvin: Some(4000),
            transition: Some(1.5),
        },
    });
    let (id, r) = http(&h, &mut seen).remove(0);
    assert_eq!(
        (r.method.as_str(), r.url.as_str()),
        ("PUT", &*format!("{BASE}/lights/1/state"))
    );
    let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"on": true, "bri": 254, "ct": 250, "transitiontime": 15})
    );
    reply(
        &mut h,
        id,
        &json!([{"success": {"/lights/1/state/on": true}},
                {"success": {"/lights/1/state/bri": 254}},
                {"success": {"/lights/1/state/ct": 250}},
                {"success": {"/lights/1/state/transitiontime": 15}}]),
    );
    assert_eq!(
        h.state(LAMP),
        Some(&EntityState::Light {
            on: Some(true),
            brightness: Some(255),
            color_temp_kelvin: Some(4000)
        }),
        "shown before the next poll"
    );

    h.send(Event::Command {
        entity: LAMP.into(),
        command: Command::TurnOff { transition: None },
    });
    let (id, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.body.as_deref(), Some(r#"{"on":false}"#));
    reply(
        &mut h,
        id,
        &json!([{"error": {"type": 201, "address": "/lights/1/state/on",
                           "description": "parameter, on, is not modifiable. Device is set to off."}}]),
    );
    assert!(
        h.messages()
            .iter()
            .any(|m| m.contains("Golvlampa: the bridge did not take a command: parameter, on"))
    );

    // Sensors take no commands.
    h.send(Event::Command {
        entity: MOTION.into(),
        command: Command::TurnOn {
            brightness: None,
            color_temp_kelvin: None,
            transition: None,
        },
    });
    assert!(http(&h, &mut seen).is_empty());
}

#[test]
fn a_dimmer_switch_reports_each_press() {
    let mut s = sensors();
    s["5"] = json!({"state": {"buttonevent": 1002, "lastupdated": "2026-12-26T15:00:00"},
                    "config": {"on": true, "battery": 100, "reachable": true},
                    "name": "Dimmer", "type": "ZLLSwitch", "modelid": "RWL021",
                    "manufacturername": "Philips", "uniqueid": "00:17:88:01:10:aa:bb:cc-02-fc00"});
    let mut h = H::new();
    h.stored = Some(json!({"key": "app-key"}));
    h.start(json!({"host": "192.168.1.207"}));
    let mut seen = 0;
    poll(&mut h, &mut seen, &lights(), &s);
    let on = "s-0017880110aabbcc-02-fc00-b1";
    let off = "s-0017880110aabbcc-02-fc00-b4";
    assert_eq!(h.entities[on].name, "Dimmer Button 1");
    let text = |v: &str| EntityState::Text {
        value: Some(v.into()),
    };
    assert_eq!(h.state(on), Some(&text("short_release")));
    assert_eq!(h.state(off), Some(&EntityState::Text { value: None }));
    // The same press again, later: published again.
    let before = h.actions.len();
    s["5"]["state"]["lastupdated"] = json!("2026-12-26T15:01:00");
    h.advance(5_000);
    poll(&mut h, &mut seen, &lights(), &s);
    assert!(
        h.actions[before..]
            .iter()
            .any(|a| matches!(a, Action::Update { entity, .. } if entity == on))
    );
    s["5"]["state"] = json!({"buttonevent": 4003, "lastupdated": "2026-12-26T15:02:00"});
    h.advance(5_000);
    poll(&mut h, &mut seen, &lights(), &s);
    assert_eq!(h.state(off), Some(&text("long_release")));
}

#[test]
fn lost_contact_marks_everything_unavailable_and_backs_off() {
    let (mut h, mut seen) = running();
    h.advance(5_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    h.send(Event::Response {
        request: id,
        result: Err(NetError::new(
            ErrorKind::Timeout,
            "192.168.1.207:80: timed out",
        )),
    });
    assert_eq!(h.state(LAMP), None);
    assert_eq!(h.state(TEMP), None);
    assert!(h.messages().iter().any(|m| m.contains("lost contact")));
    // Retries back off and don't log again.
    h.advance(5_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    h.send(Event::Response {
        request: id,
        result: Err(NetError::new(ErrorKind::Io, "refused")),
    });
    h.advance(5_000);
    assert!(
        http(&h, &mut seen).is_empty(),
        "waits longer the second time"
    );
    h.advance(5_000);
    let warnings = h
        .messages()
        .iter()
        .filter(|m| m.contains("lost contact"))
        .count();
    assert_eq!(warnings, 1);
    poll(&mut h, &mut seen, &lights(), &sensors());
    assert_eq!(h.number(TEMP), Some(21.37), "published again");
    assert!(
        h.messages()
            .iter()
            .any(|m| m.contains("in contact with the Hue Bridge again"))
    );

    // A command while out of contact is dropped with a warning.
    h.advance(5_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(&mut h, id, &json!("not json from the bridge"));
    h.send(Event::Command {
        entity: LAMP.into(),
        command: Command::TurnOff { transition: None },
    });
    assert!(http(&h, &mut seen).is_empty());
    assert!(h.messages().iter().any(|m| m.contains("command dropped")));
}

#[test]
fn a_removed_light_goes_and_a_refused_key_pairs_again() {
    let (mut h, mut seen) = running();
    let mut l = lights();
    l.as_object_mut().unwrap().remove("2");
    h.advance(5_000);
    poll(&mut h, &mut seen, &l, &sensors());
    assert!(!h.entities.contains_key(LAMP2));

    h.advance(5_000);
    let (id, _) = http(&h, &mut seen).remove(0);
    reply(
        &mut h,
        id,
        &json!([{"error": {"type": 1, "address": "/lights", "description": "unauthorized user"}}]),
    );
    assert!(
        h.messages()
            .iter()
            .any(|m| m.contains("refused enbygg's key"))
    );
    assert_eq!(h.stored, Some(json!({"key": null})));
    let (_, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.method, "POST");
}

#[test]
fn a_refused_config_key_stops_instead_of_pairing() {
    let mut h = H::new();
    h.start(json!({"host": "192.168.1.207", "key": "Old-Key-123"}));
    let mut seen = 0;
    let (id, r) = http(&h, &mut seen).remove(0);
    assert_eq!(r.url, "http://192.168.1.207/api/Old-Key-123/lights");
    reply(
        &mut h,
        id,
        &json!([{"error": {"type": 1, "address": "/lights", "description": "unauthorized user"}}]),
    );
    assert!(h.actions.iter().any(
        |a| matches!(a, Action::Fail { message } if message.contains("refused the `key` in enbygg.toml"))
    ));
    assert!(http(&h, &mut seen).is_empty(), "no pairing");
    assert!(h.stored.is_none(), "a key from the config is not saved");
}

#[test]
fn a_missing_host_is_a_config_error() {
    let mut h = H::new();
    h.start(json!({}));
    assert!(
        h.actions
            .iter()
            .any(|a| matches!(a, Action::Fail { message } if message.contains("set `host`")))
    );
}
