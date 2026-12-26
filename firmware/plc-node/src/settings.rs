//! The node's settings: Wi-Fi, broker, key, name and time zone. Kept in NVS (namespace
//! `enbygg`), set over the serial console (`set wifi_ssid Home`), with defaults from the build
//! (`ENBYGG_WIFI_SSID=… cargo build`), which suit a test board or the emulator.

use std::collections::BTreeMap;

use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};

/// Where settings sent by enbygg wait (`settings` command) until they reach the broker.
const TRY_NS: &str = "enbygg_try";

/// Every setting: its NVS key, the build-time default, and whether it is secret.
pub const KEYS: &[(&str, Option<&str>, bool)] = &[
    ("wifi_ssid", option_env!("ENBYGG_WIFI_SSID"), false),
    ("wifi_pass", option_env!("ENBYGG_WIFI_PASS"), true),
    ("mqtt_host", option_env!("ENBYGG_MQTT_HOST"), false),
    ("mqtt_port", option_env!("ENBYGG_MQTT_PORT"), false),
    ("mqtt_user", option_env!("ENBYGG_MQTT_USER"), false),
    ("mqtt_pass", option_env!("ENBYGG_MQTT_PASS"), true),
    ("key", option_env!("ENBYGG_NODE_KEY"), true),
    ("name", option_env!("ENBYGG_NODE_NAME"), false),
    // Minutes east of UTC, and whether EU summer time applies (Sweden: 60 and 1).
    ("utc_offset", option_env!("ENBYGG_UTC_OFFSET"), false),
    ("eu_dst", option_env!("ENBYGG_EU_DST"), false),
    // 1 turns every digital input around; 1 turns the screen upside down (boards with one).
    ("invert_inputs", None, false),
    ("flip_display", None, false),
];

#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub wifi_ssid: String,
    pub wifi_pass: String,
    pub mqtt_host: String,
    pub mqtt_port: u16,
    pub mqtt_user: Option<String>,
    pub mqtt_pass: Option<String>,
    pub key: Option<Vec<u8>>,
    pub name: String,
    pub utc_offset_min: i64,
    pub eu_dst: bool,
}

pub fn get(nvs: &EspNvs<NvsDefault>, key: &str) -> Option<String> {
    let mut buf = [0u8; 160];
    let stored = nvs
        .get_str(key, &mut buf)
        .ok()
        .flatten()
        .map(str::to_string);
    stored
        .or_else(|| {
            KEYS.iter()
                .find(|(k, _, _)| *k == key)
                .and_then(|(_, d, _)| d.map(str::to_string))
        })
        .filter(|v| !v.is_empty())
}

pub fn set(nvs: &mut EspNvs<NvsDefault>, key: &str, value: &str) -> Result<(), String> {
    if !KEYS.iter().any(|(k, _, _)| *k == key) {
        let names: Vec<&str> = KEYS.iter().map(|(k, _, _)| *k).collect();
        return Err(format!(
            "no setting `{key}`; the settings are {}",
            names.join(", ")
        ));
    }
    if key == "key"
        && !value.is_empty()
        && enbygg_plc_node::protocol::from_hex(value).is_none_or(|k| k.len() != 32)
    {
        return Err("the key is 64 hex digits, as `enbygg plc-key <id>` prints it".into());
    }
    nvs.set_str(key, value).map_err(|e| e.to_string())
}

/// Settings enbygg sent, on trial: they are used instead of the saved ones until they reach the
/// broker (then [`commit_trial`] saves them), and dropped if they do not.
pub struct TrialSettings {
    pub values: BTreeMap<String, String>,
}

/// Keep `values` aside and mark them for the next start.
pub fn begin_trial(
    partition: &EspDefaultNvsPartition,
    values: &BTreeMap<String, String>,
) -> Result<(), String> {
    let e = |e: esp_idf_svc::sys::EspError| e.to_string();
    let t = EspNvs::new(partition.clone(), TRY_NS, true).map_err(e)?;
    for (k, _, _) in KEYS {
        let _ = t.remove(k);
    }
    for (k, v) in values {
        if !KEYS.iter().any(|(name, _, _)| name == k) {
            return Err(format!("no setting `{k}`"));
        }
        t.set_str(k, v).map_err(e)?;
    }
    t.set_u8("boots", 0).map_err(e)?;
    t.set_u8("active", 1).map_err(e)
}

/// At start: the settings on trial, if any. Each start on trial counts; a second start that
/// never reached the broker drops them, and the saved settings are used again.
pub fn trial(partition: &EspDefaultNvsPartition) -> (Option<TrialSettings>, Option<String>) {
    let Ok(t) = EspNvs::new(partition.clone(), TRY_NS, true) else {
        return (None, None);
    };
    if t.get_u8("active").ok().flatten() != Some(1) {
        return (None, None);
    }
    let boots = t.get_u8("boots").ok().flatten().unwrap_or(0);
    if boots >= 1 {
        drop_trial(partition);
        return (
            None,
            Some("the new network settings did not reach the broker: back to the old ones".into()),
        );
    }
    let _ = t.set_u8("boots", boots + 1);
    let mut values = BTreeMap::new();
    let mut buf = [0u8; 160];
    for (k, _, _) in KEYS {
        if let Ok(Some(v)) = t.get_str(k, &mut buf) {
            values.insert(k.to_string(), v.to_string());
        }
    }
    (Some(TrialSettings { values }), None)
}

/// The settings on trial reached the broker: save them as the node's settings, all or none. If
/// one cannot be saved, the ones already written are put back, so the node never keeps half of
/// them (a new network name with the old password); the trial ends either way.
pub fn commit_trial(
    partition: &EspDefaultNvsPartition,
    nvs: &mut EspNvs<NvsDefault>,
    trial: &TrialSettings,
) -> Result<(), String> {
    let mut buf = [0u8; 160];
    let old: Vec<(&str, Option<String>)> = trial
        .values
        .keys()
        .map(|k| {
            let v = nvs.get_str(k, &mut buf).ok().flatten().map(str::to_string);
            (k.as_str(), v)
        })
        .collect();
    let mut result = Ok(());
    for (k, v) in &trial.values {
        if let Err(e) = set(nvs, k, v) {
            result = Err(e);
            break;
        }
    }
    if result.is_err() {
        for (k, v) in &old {
            let _ = match v {
                Some(v) => nvs.set_str(k, v).map(|_| true),
                None => nvs.remove(k),
            };
        }
    }
    drop_trial(partition);
    result
}

pub fn drop_trial(partition: &EspDefaultNvsPartition) {
    if let Ok(t) = EspNvs::new(partition.clone(), TRY_NS, true) {
        let _ = t.set_u8("active", 0);
        for (k, _, _) in KEYS {
            let _ = t.remove(k);
        }
    }
}

impl Settings {
    /// The saved settings, with `trial`'s on top.
    pub fn load_with(nvs: &EspNvs<NvsDefault>, id: &str, trial: Option<&TrialSettings>) -> Self {
        let mut s = Self::load(nvs, id);
        let Some(t) = trial else {
            return s;
        };
        for (k, v) in &t.values {
            match k.as_str() {
                "wifi_ssid" => s.wifi_ssid = v.clone(),
                "wifi_pass" => s.wifi_pass = v.clone(),
                "mqtt_host" => s.mqtt_host = v.clone(),
                "mqtt_port" => s.mqtt_port = v.parse().unwrap_or(s.mqtt_port),
                "mqtt_user" => s.mqtt_user = Some(v.clone()).filter(|v| !v.is_empty()),
                "mqtt_pass" => s.mqtt_pass = Some(v.clone()).filter(|v| !v.is_empty()),
                _ => {}
            }
        }
        s
    }

    pub fn load(nvs: &EspNvs<NvsDefault>, id: &str) -> Self {
        let offset: i64 = get(nvs, "utc_offset")
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        Self {
            wifi_ssid: get(nvs, "wifi_ssid").unwrap_or_default(),
            wifi_pass: get(nvs, "wifi_pass").unwrap_or_default(),
            mqtt_host: get(nvs, "mqtt_host").unwrap_or_default(),
            mqtt_port: get(nvs, "mqtt_port")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1883),
            mqtt_user: get(nvs, "mqtt_user"),
            mqtt_pass: get(nvs, "mqtt_pass"),
            key: get(nvs, "key").and_then(|k| enbygg_plc_node::protocol::from_hex(&k)),
            name: get(nvs, "name")
                .unwrap_or_else(|| format!("PLC node {}", &id[id.len().saturating_sub(6)..])),
            utc_offset_min: offset,
            eu_dst: get(nvs, "eu_dst")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(offset == 60),
        }
    }
}
