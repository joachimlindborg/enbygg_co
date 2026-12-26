//! Looking after a node from enbygg: restart, firmware updates, network settings, and what the
//! node reports about itself.

use serde_json::{Value as Json, json};

use crate::protocol::{hide_secret, reveal_secret, seal};
use crate::remote::Update;
use crate::{Clock, Input, Node, NodeConfig, Output, Stored};
use enbygg_rules::WallClock;

const ID: &str = "b81f3fc87ee8";
const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";
const SHA: &str = "208a5c8b269bf644208a5c8b269bf644208a5c8b269bf644208a5c8b269bf644";

fn clock(s: f64) -> Clock {
    Clock {
        mono_us: (s * 1e6) as i64,
        wall: WallClock { tod: 0, weekday: 1 },
    }
}

fn config(key: bool) -> NodeConfig {
    NodeConfig {
        id: ID.into(),
        name: "Relay-1CH".into(),
        board: "waveshare-esp32s3-relay-1ch".into(),
        firmware: "0.2.0".into(),
        key: key.then(|| KEY.to_vec()),
        reset_reason: Some("power on".into()),
        slot: Some("ota_0".into()),
        update_room: Some(3 * 1024 * 1024),
        ..NodeConfig::default()
    }
}

struct T {
    node: Node,
    out: Vec<Output>,
    counter: u64,
    now: f64,
}

impl T {
    fn new(key: bool) -> Self {
        let (node, out) = Node::new(config(key), Stored::default(), &[], clock(0.0));
        let mut t = T {
            node,
            out,
            counter: 0,
            now: 0.0,
        };
        t.handle(Input::Connected);
        t
    }

    fn handle(&mut self, input: Input) {
        self.now += 1.0;
        let out = self.node.handle(input, clock(self.now));
        self.out.extend(out);
    }

    fn cmd(&mut self, msg: Json) {
        self.counter += 1;
        let payload = seal(Some(KEY), self.counter, &msg);
        self.handle(Input::Message {
            topic: format!("enbygg/plc/{ID}/cmd"),
            payload,
        });
    }

    fn status(&self) -> Json {
        self.out
            .iter()
            .rev()
            .find_map(|o| match o {
                Output::Publish { topic, payload, .. } if topic.ends_with("/status") => {
                    serde_json::from_slice(payload).ok()
                }
                _ => None,
            })
            .unwrap_or(Json::Null)
    }

    fn logs(&self) -> String {
        self.out
            .iter()
            .filter_map(|o| match o {
                Output::Log { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn take<F: Fn(&Output) -> bool>(&mut self, f: F) -> Vec<Output> {
        let (hit, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.out).into_iter().partition(f);
        self.out = rest;
        hit
    }
}

fn update_cmd(size: u64) -> Json {
    json!({
        "cmd": "update", "version": "0.3.0", "port": 8124,
        "path": format!("/firmware/{SHA}.bin"), "size": size, "sha256": SHA,
    })
}

#[test]
fn the_status_says_how_the_node_is_doing() {
    let mut t = T::new(true);
    t.handle(Input::Radio { rssi: -61 });
    t.handle(Input::Warn {
        text: "Wi-Fi: lost".into(),
    });
    t.cmd(json!({"cmd": "trigger"}));
    let s = t.status();
    assert_eq!(s["firmware"], "0.2.0");
    assert_eq!(s["reset_reason"], "power on");
    assert_eq!(s["slot"], "ota_0");
    assert_eq!(s["rssi"], -61);
    assert_eq!(s["warnings"][0]["text"], "Wi-Fi: lost");
    // Only the latest few warnings are kept.
    for i in 0..15 {
        t.handle(Input::Warn {
            text: format!("warning {i}"),
        });
    }
    t.cmd(json!({"cmd": "trigger"}));
    let w = t.status()["warnings"].as_array().unwrap().clone();
    assert_eq!(w.len(), 10);
    assert_eq!(w[9]["text"], "warning 14");
}

#[test]
fn reboot_restarts_after_saying_so() {
    let mut t = T::new(true);
    t.cmd(json!({"cmd": "reboot"}));
    let i_status = t
        .out
        .iter()
        .rposition(|o| matches!(o, Output::Publish { topic, .. } if topic.ends_with("/status")));
    let i_reboot = t
        .out
        .iter()
        .position(|o| matches!(o, Output::Reboot { .. }));
    assert!(
        i_status.unwrap() < i_reboot.unwrap(),
        "the status goes out first"
    );
    // A node without a key does not restart for anyone who can reach the broker.
    let mut t = T::new(false);
    t.cmd(json!({"cmd": "reboot"}));
    assert!(!t.out.iter().any(|o| matches!(o, Output::Reboot { .. })));
}

#[test]
fn an_update_is_fetched_checked_and_then_booted() {
    let mut t = T::new(true);
    t.cmd(update_cmd(1_600_000));
    let fetch = t.take(|o| matches!(o, Output::Update(_)));
    assert_eq!(
        fetch,
        vec![Output::Update(Update {
            version: "0.3.0".into(),
            port: 8124,
            path: format!("/firmware/{SHA}.bin"),
            size: 1_600_000,
            sha256: SHA.into(),
        })]
    );
    assert_eq!(t.status()["update"]["state"], "fetching");
    // A second one while the first is fetched is refused.
    t.cmd(update_cmd(1_600_000));
    assert!(t.take(|o| matches!(o, Output::Update(_))).is_empty());
    t.handle(Input::UpdateProgress { done: 800_000 });
    assert_eq!(t.status()["update"]["percent"], 50);
    // Not booted before it is checked.
    assert!(t.take(|o| matches!(o, Output::Reboot { .. })).is_empty());
    t.handle(Input::UpdateDone { result: Ok(()) });
    assert_eq!(t.status()["update"]["state"], "restarting");
    assert_eq!(t.take(|o| matches!(o, Output::Reboot { .. })).len(), 1);
}

#[test]
fn a_bad_update_is_not_booted() {
    let mut t = T::new(true);
    t.cmd(update_cmd(1_600_000));
    assert_eq!(t.take(|o| matches!(o, Output::Update(_))).len(), 1);
    t.handle(Input::UpdateDone {
        result: Err("the SHA-256 does not match".into()),
    });
    assert!(t.take(|o| matches!(o, Output::Reboot { .. })).is_empty());
    let s = t.status();
    assert_eq!(s["update"]["state"], "failed");
    assert!(t.logs().contains("does not match"));
    // And another can be tried.
    t.cmd(update_cmd(1_600_000));
    assert_eq!(t.take(|o| matches!(o, Output::Update(_))).len(), 1);
}

#[test]
fn updates_that_do_not_fit_or_are_not_signed_are_refused() {
    let mut t = T::new(true);
    t.cmd(update_cmd(4 * 1024 * 1024));
    let mut bad_hash = update_cmd(1000);
    bad_hash["sha256"] = json!("abc");
    t.cmd(bad_hash);
    let mut bad_path = update_cmd(1000);
    bad_path["path"] = json!("/../../etc?x=1");
    t.cmd(bad_path);
    assert!(t.take(|o| matches!(o, Output::Update(_))).is_empty());
    let logs = t.logs();
    assert!(logs.contains("room for 3072 KiB"), "{logs}");
    assert!(logs.contains("64 hex digits"), "{logs}");
    assert!(logs.contains("not a plain path"), "{logs}");

    // A node without a key takes unsigned programs (for development), but never firmware.
    let mut open = T::new(false);
    open.cmd(update_cmd(1000));
    assert!(open.take(|o| matches!(o, Output::Update(_))).is_empty());
    assert!(open.logs().contains("must be signed"));

    // A firmware that cannot update says so.
    let mut cfg = config(true);
    cfg.update_room = None;
    let (mut node, _) = Node::new(cfg, Stored::default(), &[], clock(0.0));
    let out = node.handle(
        Input::Message {
            topic: format!("enbygg/plc/{ID}/cmd"),
            payload: seal(Some(KEY), 1, &update_cmd(1000)),
        },
        clock(1.0),
    );
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Log { text, .. } if text.contains("flash it over USB")))
    );
}

#[test]
fn new_settings_are_tried_with_the_password_hidden() {
    let mut t = T::new(true);
    let nonce = "1767000000000-7";
    let hidden = hide_secret(KEY, nonce, "a long Wi-Fi password");
    assert!(!hidden.contains("password"));
    t.cmd(json!({
        "cmd": "settings", "nonce": nonce,
        "wifi_ssid": "joxehome-5g", "wifi_pass": hidden, "mqtt_port": 1883,
    }));
    let tried = t.take(|o| matches!(o, Output::TrySettings { .. }));
    let Some(Output::TrySettings { values }) = tried.first() else {
        panic!("no TrySettings: {}", t.logs());
    };
    assert_eq!(values["wifi_ssid"], "joxehome-5g");
    assert_eq!(values["wifi_pass"], "a long Wi-Fi password");
    assert_eq!(values["mqtt_port"], "1883");
    assert!(t.logs().contains("old settings come back"));
}

#[test]
fn settings_that_cannot_be_changed_or_read_are_refused() {
    let mut t = T::new(true);
    t.cmd(json!({"cmd": "settings", "key": "00"}));
    t.cmd(json!({"cmd": "settings", "nonce": "n", "wifi_pass": "plain text"}));
    t.cmd(json!({"cmd": "settings", "wifi_pass": hide_secret(KEY, "n", "pw")}));
    t.cmd(json!({"cmd": "settings", "mqtt_port": "http"}));
    t.cmd(json!({"cmd": "settings"}));
    assert!(
        t.take(|o| matches!(o, Output::TrySettings { .. }))
            .is_empty()
    );
    let logs = t.logs();
    assert!(logs.contains("`key` cannot be changed remotely"), "{logs}");
    assert!(logs.contains("must come hidden"), "{logs}");
    assert!(logs.contains("must be a port number"), "{logs}");
    assert!(logs.contains("no settings to change"), "{logs}");
    let mut open = T::new(false);
    open.cmd(json!({"cmd": "settings", "wifi_ssid": "x"}));
    assert!(
        open.take(|o| matches!(o, Output::TrySettings { .. }))
            .is_empty()
    );
}

#[test]
fn hidden_secrets_come_back_only_with_the_same_key_and_nonce() {
    let long = "x".repeat(70);
    let h = hide_secret(KEY, "n1", &long);
    assert_eq!(reveal_secret(KEY, "n1", &h).as_deref(), Some(long.as_str()));
    assert_ne!(reveal_secret(KEY, "n2", &h).as_deref(), Some(long.as_str()));
    assert_ne!(
        hide_secret(KEY, "n1", "same"),
        hide_secret(KEY, "n2", "same")
    );
    assert_eq!(reveal_secret(KEY, "n1", "not hex"), None);
}
