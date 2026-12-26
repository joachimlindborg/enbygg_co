//! Looking after a node from enbygg: restart it, update its firmware over Wi-Fi, change its
//! Wi-Fi and broker settings. All three come as signed commands; this module checks them, and
//! the firmware carries them out ([`crate::Output::Update`], [`crate::Output::TrySettings`],
//! [`crate::Output::Reboot`]).
//!
//! The safety nets are the firmware's: a new firmware that cannot reach the broker is rolled
//! back, and new settings that do not connect are replaced by the old ones.

use std::collections::BTreeMap;

use serde_json::Value as Json;

use crate::protocol;

/// The settings enbygg may change, with their longest value and whether they are secret (sent
/// hidden with [`protocol::hide_secret`]). The node's key and name are not among them: those
/// stay on the console.
pub const SETTINGS: &[(&str, usize, bool)] = &[
    ("wifi_ssid", 32, false),
    ("wifi_pass", 64, true),
    ("mqtt_host", 63, false),
    ("mqtt_port", 5, false),
    ("mqtt_user", 64, false),
    ("mqtt_pass", 64, true),
];

/// A firmware update to fetch: `http://<the broker's host>:<port><path>`, `size` bytes whose
/// SHA-256 is `sha256`. The signed command carries the hash, so the image itself needs no
/// signature: the firmware refuses it unless its hash matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub port: u16,
    pub path: String,
    pub size: u32,
    pub sha256: String,
}

/// Check an `update` command: `{version, port, path, size, sha256}`. `room` is the largest
/// image the node can take, `None` if it cannot update over Wi-Fi.
pub fn parse_update(msg: &Json, room: Option<u32>) -> Result<Update, String> {
    let room = room.ok_or("this node's firmware cannot update over Wi-Fi; flash it over USB")?;
    let text = |k: &str| msg[k].as_str().unwrap_or_default().trim().to_string();
    let version = text("version");
    if version.is_empty() || version.len() > 32 {
        return Err("the update has no version".into());
    }
    let port = msg["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or("the update has no port")?;
    let path = text("path");
    if !path.starts_with('/')
        || path.len() > 200
        || !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c))
    {
        return Err("the update's path is not a plain path".into());
    }
    let size = msg["size"]
        .as_u64()
        .and_then(|s| u32::try_from(s).ok())
        .filter(|s| *s > 0)
        .ok_or("the update has no size")?;
    if size > room {
        return Err(format!(
            "the update is {} KiB; this node has room for {} KiB",
            size / 1024,
            room / 1024
        ));
    }
    let sha256 = text("sha256").to_ascii_lowercase();
    if sha256.len() != 64 || protocol::from_hex(&sha256).is_none() {
        return Err("the update's sha256 is not 64 hex digits".into());
    }
    Ok(Update {
        version,
        port,
        path,
        size,
        sha256,
    })
}

/// Check a `settings` command: `{nonce, wifi_ssid?, wifi_pass?, …}` with the secret ones
/// hidden under `key` and `nonce`. Returns the settings in plain text.
pub fn parse_settings(msg: &Json, key: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let Some(obj) = msg.as_object() else {
        return Err("settings must be an object".into());
    };
    let nonce = msg["nonce"].as_str().unwrap_or_default();
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        if k == "cmd" || k == "nonce" {
            continue;
        }
        let Some((_, max, secret)) = SETTINGS.iter().find(|(name, _, _)| name == k) else {
            let names: Vec<&str> = SETTINGS.iter().map(|(n, _, _)| *n).collect();
            return Err(format!(
                "`{k}` cannot be changed remotely; these can: {}",
                names.join(", ")
            ));
        };
        let raw = v
            .as_str()
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
            .ok_or_else(|| format!("{k} must be text"))?;
        let value = if *secret {
            if nonce.is_empty() {
                return Err(format!("{k} must come hidden, with a nonce"));
            }
            protocol::reveal_secret(key, nonce, &raw).ok_or_else(|| {
                format!("{k} could not be read: was it hidden with this node's key?")
            })?
        } else {
            raw
        };
        if value.len() > *max {
            return Err(format!("{k} is longer than {max} characters"));
        }
        if k == "mqtt_port" && !value.parse::<u16>().is_ok_and(|p| p > 0) {
            return Err("mqtt_port must be a port number".into());
        }
        if (k == "wifi_ssid" || k == "mqtt_host") && value.is_empty() {
            return Err(format!("{k} cannot be empty"));
        }
        out.insert(k.clone(), value);
    }
    if out.is_empty() {
        return Err("no settings to change".into());
    }
    Ok(out)
}
