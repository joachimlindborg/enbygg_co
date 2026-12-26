//! Finding the devices on a node's bus (`plc_nodes.modbus_find`): which unit addresses answer,
//! and, if asked, at which speed and parity. A unit answers when it sends anything back, a value
//! or a refusal (an exception); a garbled reply means something is there at other settings.
//! Each try is one signed `bus_read` of one register, like a register scan's.

use std::time::Instant;

use enbygg_core::service::{SupportsResponse, handler};
use enbygg_core::{Hass, ServiceError};
use serde_json::{Map, Value as Json, json};

use crate::scan::{claim, number, raw_read};
use crate::{PLATFORM, Shared};

/// The settings tried with `speeds: true`, most common first.
const SETTINGS: &[(u32, &str)] = &[
    (9600, "none"),
    (19200, "none"),
    (9600, "even"),
    (19200, "even"),
    (38400, "none"),
    (115200, "none"),
    (4800, "none"),
    (2400, "none"),
    (9600, "odd"),
    (19200, "odd"),
];
/// The units tried at each setting with `speeds: true`, unless given: trying all 247 at ten
/// settings takes about 20 minutes.
const SPEEDS_LAST_UNIT: u16 = 16;

pub(crate) fn register(hass: &Hass, shared: &Shared) {
    let s = shared.clone();
    hass.register_service(
        PLATFORM,
        "modbus_find",
        json!({
            "name": "Find Modbus devices",
            "description": "Try each unit address on a node's RS-485 bus to see which answer, \
                            and with speeds: true also each common speed and parity. Only reads \
                            one register per try.",
            "fields": {
                "node": {"description": "The node whose bus to search", "required": true},
                "first": {"description": "First unit address (default 1)"},
                "last": {"description": "Last unit address (default 247, or 16 with speeds)"},
                "speeds": {"description": "Also try 2400–115200 baud and even/odd parity"},
                "address": {"description": "The holding register to read (default 0)"},
            }
        }),
        SupportsResponse::Only,
        handler(move |call| {
            let s = s.clone();
            async move {
                run(&s, &call.data)
                    .await
                    .map(Some)
                    .map_err(ServiceError::Failed)
            }
        }),
    );
}

/// What one try found.
#[derive(Debug, PartialEq)]
enum Heard {
    Answer,
    Refusal,
    Garbled(String),
    Nothing,
}

fn heard(answer: &Json) -> Heard {
    if answer["ok"] == true {
        Heard::Answer
    } else if answer.get("exception").is_some() {
        Heard::Refusal
    } else if answer["error"] == "no answer" {
        Heard::Nothing
    } else {
        Heard::Garbled(answer["error"].as_str().unwrap_or("bad reply").to_string())
    }
}

async fn run(shared: &Shared, data: &Map<String, Json>) -> Result<Json, String> {
    let node_name = data["node"]
        .as_str()
        .ok_or("node is required: the name of a PLC node with an RS-485 bus")?;
    let speeds = data.get("speeds").and_then(Json::as_bool).unwrap_or(false);
    let first = number(data, "first", 1)?;
    let last = number(data, "last", if speeds { SPEEDS_LAST_UNIT } else { 247 })?;
    if !(1..=247).contains(&first) || !(first..=247).contains(&last) {
        return Err("units are 1–247, first no higher than last".into());
    }
    let address = number(data, "address", 0)?;
    let (node, bus) = {
        let g = shared.lock();
        let node = g.find(node_name)?;
        let bus = g
            .buses
            .iter()
            .find(|d| d.cfg.node.eq_ignore_ascii_case(node_name) || d.cfg.node == node)
            .map(|d| (d.cfg.baud, d.cfg.parity.clone()))
            .ok_or_else(|| {
                format!(
                    "{node_name} has no RS-485 bus set up: add a [[plc_nodes.modbus]] device \
                     on it (without a profile is fine)"
                )
            })?;
        (node, bus)
    };
    let _busy = claim(shared, &node, node_name)?;
    let settings: Vec<(u32, String)> = if speeds {
        SETTINGS.iter().map(|(b, p)| (*b, p.to_string())).collect()
    } else {
        vec![bus.clone()]
    };
    tracing::info!(
        "plc nodes: looking for Modbus units {first}–{last} on {node_name}'s bus at {} setting(s)",
        settings.len()
    );

    let started = Instant::now();
    let mut found = Vec::new();
    let mut garbled = Vec::new();
    let mut tries = 0u32;
    for (baud, parity) in &settings {
        for unit in first..=last {
            let mut read = json!({
                "unit": unit, "table": "holding", "address": address, "count": 1,
            });
            if speeds {
                read["baud"] = json!(baud);
                read["parity"] = json!(parity);
                read["stop_bits"] = json!(if parity == "none" { 2 } else { 1 });
            }
            tries += 1;
            let Some(answer) = raw_read(shared, &node, read).await? else {
                return Err(format!(
                    "{node_name} stopped answering during the search (after {tries} tries)"
                ));
            };
            let at = json!({"unit": unit, "baud": baud, "parity": parity});
            match heard(&answer) {
                Heard::Answer => found.push(with(at, "value", answer["values"][0].clone())),
                Heard::Refusal => found.push(with(at, "refused", answer["error"].clone())),
                Heard::Garbled(e) => garbled.push(with(at, "error", json!(e))),
                Heard::Nothing => {}
            }
        }
    }
    tracing::info!(
        "plc nodes: found {} Modbus unit(s) on {node_name}'s bus in {tries} tries",
        found.len()
    );
    let mut out = json!({
        "node": node_name,
        "found": found,
        "tries": tries,
        "seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
    });
    if !garbled.is_empty() {
        out["garbled"] = json!(garbled);
        out["hint"] =
            json!("garbled replies mean a device is there at other settings: try speeds: true");
    }
    if out["found"].as_array().is_some_and(Vec::is_empty) && garbled.is_empty() {
        out["hint"] = json!(
            "nothing answered: check A/B (swap them), GND, termination, and that the device's \
             Modbus is turned on"
        );
    }
    Ok(out)
}

fn with(mut at: Json, key: &str, value: Json) -> Json {
    at[key] = value;
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_answers_refusals_noise_and_silence_apart() {
        assert_eq!(heard(&json!({"ok": true, "values": [3]})), Heard::Answer);
        assert_eq!(
            heard(&json!({"ok": false, "error": "illegal address", "exception": 2})),
            Heard::Refusal
        );
        assert_eq!(
            heard(&json!({"ok": false, "error": "no answer"})),
            Heard::Nothing
        );
        assert_eq!(
            heard(&json!({"ok": false, "error": "bad CRC"})),
            Heard::Garbled("bad CRC".into())
        );
    }
}
