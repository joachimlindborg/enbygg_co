//! Services that plugins offer (`modbus.scan`). Each is registered with the kernel once, as
//! `<plugin id>.<service>`, and a call goes to the instance it names: by its `name`, its
//! `host` or its id, or the only one when there is one. The instance answers with a reply
//! action, possibly many events later (a register scan takes hundreds of reads).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use enbygg_core::service::{ServiceData, SupportsResponse, handler};
use enbygg_core::{Hass, ServiceError};
use enbygg_plugin::{Json, Manifest, config_str};
use parking_lot::Mutex;
use serde_json::{Map, json};
use tokio::sync::{mpsc, oneshot};

use crate::runner::Msg;

/// How long a caller waits for a plugin's answer.
const CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Service domains of the server itself, entity domains included, whether or not they have
/// registered anything yet when a plugin starts (rules and PLC nodes start after plugins).
const RESERVED: &[&str] = &[
    "automation",
    "binary_sensor",
    "demo",
    "frontend",
    "history",
    "homeassistant",
    "light",
    "logbook",
    "notify",
    "persistent_notification",
    "plc_nodes",
    "recorder",
    "rules",
    "scene",
    "script",
    "select",
    "sensor",
    "sun",
    "switch",
    "system_log",
];

struct Endpoint {
    tx: mpsc::Sender<Msg>,
    /// What a caller may name it by: its id, then its `name` and `host`, if set.
    names: Vec<String>,
}

/// Plugin id → instance id → where its calls go; and the `domain.service`s plugins registered,
/// so a plugin can't take over anyone else's.
#[derive(Default)]
pub(crate) struct Directory {
    endpoints: Mutex<BTreeMap<String, BTreeMap<String, Endpoint>>>,
    owned: Mutex<BTreeSet<(String, String)>>,
}

impl Directory {
    /// The running instance of `plugin` that `wanted` names, or the only one. An instance that
    /// stopped for good (its queue is closed) no longer counts.
    fn pick(&self, plugin: &str, wanted: Option<&str>) -> Result<mpsc::Sender<Msg>, String> {
        let g = self.endpoints.lock();
        let every: Vec<&Endpoint> = g
            .get(plugin)
            .map(|m| m.values().collect())
            .unwrap_or_default();
        let named = |e: &Endpoint, w: &str| e.names.iter().any(|n| n.eq_ignore_ascii_case(w));
        let all: Vec<&Endpoint> = every
            .iter()
            .copied()
            .filter(|e| !e.tx.is_closed())
            .collect();
        // Only when no running instance answers to the name does a stopped one explain why.
        if let Some(w) = wanted
            && !all.iter().any(|e| named(e, w))
            && let Some(gone) = every.iter().find(|e| e.tx.is_closed() && named(e, w))
        {
            let id = gone.names.first().map_or(w, String::as_str);
            return Err(format!(
                "the {plugin} plugin `{id}` has stopped: see the log for why"
            ));
        }
        let listed = || {
            all.iter()
                .filter_map(|e| e.names.get(1).or(e.names.first()).map(String::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match wanted {
            None => match all.as_slice() {
                [one] => Ok(one.tx.clone()),
                [] => Err(format!("no {plugin} plugin is running")),
                _ => Err(format!(
                    "there are several {plugin} plugins: say which with `instance` ({})",
                    listed()
                )),
            },
            Some(w) => {
                let hits: Vec<&&Endpoint> = all.iter().filter(|e| named(e, w)).collect();
                match hits.as_slice() {
                    [one] => Ok(one.tx.clone()),
                    [] => Err(format!(
                        "no {plugin} plugin called `{w}`; there are: {}",
                        listed()
                    )),
                    _ => Err(format!(
                        "`{w}` names several {plugin} plugins: use the id instead"
                    )),
                }
            }
        }
    }
}

/// Make `instance`'s services callable. Called each time the instance's runner starts.
pub(crate) fn offer(
    hass: &Hass,
    manifest: &Manifest,
    instance: &str,
    config: &Json,
    tx: mpsc::Sender<Msg>,
) {
    if manifest.services.is_empty() {
        return;
    }
    let dir = hass.extension::<Directory>();

    // A plugin's id becomes a service domain only if nothing else uses it: a plugin called
    // `light` must not replace `light.turn_on` for the whole house.
    let foreign: Vec<String> = {
        let owned = dir.owned.lock();
        hass.services().describe()[manifest.id.as_str()]
            .as_object()
            .map(|d| {
                d.keys()
                    .filter(|s| !owned.contains(&(manifest.id.clone(), (*s).clone())))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    };
    if RESERVED.contains(&manifest.id.as_str()) || !foreign.is_empty() {
        tracing::error!(
            "{instance}: its services are not offered: `{}` is the server's own service domain, \
             and a plugin may not add to it or replace it",
            manifest.id
        );
        return;
    }

    let mut names = vec![instance.to_string()];
    for key in ["name", "host"] {
        if let Some(v) = config_str(config, key).filter(|v| !v.trim().is_empty()) {
            names.push(v);
        }
    }
    dir.endpoints
        .lock()
        .entry(manifest.id.clone())
        .or_default()
        .insert(instance.to_string(), Endpoint { tx, names });

    for svc in &manifest.services {
        dir.owned
            .lock()
            .insert((manifest.id.clone(), svc.name.clone()));
        let mut fields = Map::new();
        for f in &svc.fields {
            fields.insert(
                f.key.clone(),
                json!({"description": f.help, "required": f.required}),
            );
        }
        fields.insert(
            "instance".into(),
            json!({"description": format!(
                "Which {} to use, by its name, host or id (needed only when there are several)",
                manifest.name
            )}),
        );
        let (plugin, service) = (manifest.id.clone(), svc.name.clone());
        let dir = Arc::clone(&dir);
        hass.register_service(
            &manifest.id,
            &svc.name,
            json!({
                "name": format!("{} {}", manifest.name, svc.name.replace('_', " ")),
                "description": svc.description,
                "fields": fields,
            }),
            SupportsResponse::Optional,
            handler(move |call| {
                let (dir, plugin, service) = (Arc::clone(&dir), plugin.clone(), service.clone());
                async move {
                    route(&dir, &plugin, &service, call.data)
                        .await
                        .map(Some)
                        .map_err(ServiceError::Failed)
                }
            }),
        );
    }
}

/// `instance` stopped for good: calls no longer go to it, and a plugin with no instance left
/// offers no services.
pub(crate) fn withdraw(hass: &Hass, manifest: &Manifest, instance: &str) {
    if manifest.services.is_empty() {
        return;
    }
    let dir = hass.extension::<Directory>();
    let mut endpoints = dir.endpoints.lock();
    let Some(m) = endpoints.get_mut(&manifest.id) else {
        return;
    };
    m.remove(instance);
    if !m.is_empty() {
        return;
    }
    endpoints.remove(&manifest.id);
    let mut owned = dir.owned.lock();
    for svc in &manifest.services {
        if owned.remove(&(manifest.id.clone(), svc.name.clone())) {
            hass.services().remove(&manifest.id, &svc.name);
        }
    }
}

async fn route(
    dir: &Directory,
    plugin: &str,
    service: &str,
    mut data: ServiceData,
) -> Result<Json, String> {
    let wanted = match data.remove("instance") {
        None | Some(Json::Null) => None,
        Some(Json::String(s)) => Some(s),
        Some(other) => return Err(format!("`instance` must be a name, not {other}")),
    };
    let tx = dir.pick(plugin, wanted.as_deref())?;
    let (reply, rx) = oneshot::channel();
    tx.send(Msg::Call {
        service: service.to_string(),
        data: Json::Object(data),
        reply,
        sent: tokio::time::Instant::now(),
    })
    .await
    .map_err(|_| format!("the {plugin} plugin is not running"))?;
    match tokio::time::timeout(CALL_TIMEOUT, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(format!("the {plugin} plugin stopped before answering")),
        Err(_) => Err(format!(
            "the {plugin} plugin did not answer within {} minutes",
            CALL_TIMEOUT.as_secs() / 60
        )),
    }
}
