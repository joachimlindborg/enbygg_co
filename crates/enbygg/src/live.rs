//! Changing the config without a restart (design §9).
//!
//! `enbygg.toml` is watched. A change is parsed and checked as a whole first: if anything is
//! wrong, nothing changes and the running config stays. Then each part applies only its own
//! difference: a plugin instance whose section changed restarts with the new one, a new one
//! starts, a removed one stops; a changed `[[plc_nodes.modbus]]` device gets its new settings
//! without the others noticing. Sections that can't change live yet are named in the log.
//!
//! `homeassistant.reload_all` (the frontend's "Reload all" in Developer tools) checks the file
//! at once and answers with what changed, or with what is wrong.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use enbygg_core::Hass;
use enbygg_core::service::{ServiceError, SupportsResponse, handler};
use enbygg_plugin_host::{InstanceSpec, Running};
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, oneshot};

use crate::{Config, plugin_instances};

/// How often the file is looked at.
const POLL: Duration = Duration::from_secs(2);
/// A change is read once the file has looked the same for this long, so an editor (or a copy
/// over the network) has finished writing.
const SETTLE: Duration = Duration::from_millis(300);
/// At most this many settle waits for a file that keeps changing.
const SETTLE_TRIES: u32 = 20;

struct Plugin {
    fingerprint: String,
    running: Running,
}

/// What the running server was configured with, and the parts that can change.
pub(crate) struct Live {
    hass: Hass,
    config_dir: PathBuf,
    applied: Config,
    /// The text last applied, so saving an unchanged file does nothing.
    applied_text: Option<String>,
    plugins: BTreeMap<String, Plugin>,
    /// How enbygg's own MQTT client reaches the built-in broker, for Zigbee2MQTT.
    broker_client: Option<Json>,
    #[cfg(feature = "plc-nodes")]
    pub(crate) plc: Option<enbygg_plc_nodes::PlcNodes>,
}

/// What a checked change will do.
struct Plan {
    config: Config,
    text: String,
    plugins: Vec<(InstanceSpec, String)>,
    #[cfg(feature = "plc-nodes")]
    modbus: Option<Vec<enbygg_plc_nodes::modbus::ModbusDevice>>,
}

/// The outcome of a change: what was applied, and what waits for the next start.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Applied {
    pub done: Vec<String>,
    pub later: Vec<String>,
}

type Request = oneshot::Sender<Result<Applied, String>>;

impl Live {
    pub(crate) fn new(
        hass: &Hass,
        config_dir: &Path,
        config: Config,
        applied_text: Option<String>,
        broker_client: Option<Json>,
    ) -> Self {
        Self {
            hass: hass.clone(),
            config_dir: config_dir.to_path_buf(),
            applied: config,
            applied_text,
            plugins: BTreeMap::new(),
            broker_client,
            #[cfg(feature = "plc-nodes")]
            plc: None,
        }
    }

    /// Start the instances of the config the server started with.
    pub(crate) fn start_plugins(&mut self, specs: Vec<(InstanceSpec, String)>) {
        for (spec, fingerprint) in self.with_implicit(specs) {
            let id = spec.id.clone();
            let running = enbygg_plugin_host::start(&self.hass, spec, &self.storage());
            self.plugins.insert(
                id,
                Plugin {
                    fingerprint,
                    running,
                },
            );
        }
    }

    fn storage(&self) -> PathBuf {
        self.config_dir.join(".storage")
    }

    /// Instances the server adds itself: Zigbee2MQTT on the built-in broker needs no section.
    fn with_implicit(&self, specs: Vec<(InstanceSpec, String)>) -> Vec<(InstanceSpec, String)> {
        #[cfg(all(feature = "broker", feature = "zigbee2mqtt"))]
        if let Some(client) = &self.broker_client
            && !specs
                .iter()
                .any(|(s, _)| s.factory.manifest().id == "zigbee2mqtt")
        {
            let mut specs = specs;
            specs.push((
                InstanceSpec {
                    id: "zigbee2mqtt".into(),
                    factory: enbygg_plugin_host::native::<enbygg_plugin_zigbee2mqtt::Zigbee2Mqtt>(),
                    config: client.clone(),
                },
                format!("built-in broker {client}"),
            ));
            return specs;
        }
        let _ = &self.broker_client;
        specs
    }

    /// Follow `path` and apply its changes, and offer `homeassistant.reload_all`.
    pub(crate) fn watch(self, path: PathBuf) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        self.hass.register_service(
            "homeassistant",
            "reload_all",
            json!({
                "name": "Reload all",
                "description": "Apply enbygg.toml now. Only what changed restarts.",
                "fields": {},
            }),
            SupportsResponse::Optional,
            handler(move |_call| {
                let tx = tx.clone();
                async move {
                    let (reply, answer) = oneshot::channel();
                    tx.send(reply)
                        .map_err(|_| ServiceError::Failed("config watching stopped".into()))?;
                    let applied = answer
                        .await
                        .map_err(|_| ServiceError::Failed("config watching stopped".into()))?
                        .map_err(ServiceError::Failed)?;
                    Ok(Some(
                        json!({"applied": applied.done, "next_start": applied.later}),
                    ))
                }
            }),
        );
        let mut live = self;
        tokio::spawn(async move {
            // Nothing seen yet: the first look compares the text with what the server started
            // with, so an edit made while it was starting is applied too.
            let mut seen = vec![Some((u64::MAX, std::time::UNIX_EPOCH))];
            let mut tick = tokio::time::interval(POLL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let asked = tokio::select! {
                    _ = tick.tick() => None,
                    r = rx.recv() => match r {
                        Some(r) => Some(r),
                        None => return,
                    },
                };
                if asked.is_none() {
                    // The file, and the `.wasm` files it names: a rebuilt plugin counts too.
                    let mut now = live.stamps(&path);
                    if now == seen {
                        continue;
                    }
                    for _ in 0..SETTLE_TRIES {
                        tokio::time::sleep(SETTLE).await;
                        let again = live.stamps(&path);
                        if again == now {
                            break;
                        }
                        now = again;
                    }
                }
                // Taken before the file is read, so a save made while this one is applied is
                // seen as new next time round.
                let before = live.stamps(&path);
                let result = match std::fs::read_to_string(&path) {
                    Ok(text) => live.reload(text).await,
                    Err(e) => Err(format!("{}: {e}", path.display())),
                };
                match &result {
                    Ok(a) if a.done.is_empty() && a.later.is_empty() => {
                        if asked.is_some() {
                            tracing::info!("enbygg.toml: nothing changed");
                        }
                    }
                    Ok(a) => {
                        for d in &a.done {
                            tracing::info!("enbygg.toml: {d}");
                        }
                        for l in &a.later {
                            tracing::warn!("enbygg.toml: {l}");
                        }
                    }
                    Err(e) => tracing::error!("enbygg.toml: {e}; the running config stays"),
                }
                seen = before;
                if let Some(reply) = asked {
                    let _ = reply.send(result);
                }
            }
        });
    }

    /// Check a new text of `enbygg.toml`, then apply it. An unchanged text does nothing.
    #[cfg(test)]
    pub(crate) async fn change(&mut self, text: String) -> Result<Applied, String> {
        if self.applied_text.as_deref() == Some(text.as_str()) {
            return Ok(Applied::default());
        }
        self.reload(text).await
    }

    /// Check `enbygg.toml` and apply what differs from what runs, even if its text is the same:
    /// a rebuilt `.wasm` restarts its instances, and an instance that refused its config is
    /// started again.
    pub(crate) async fn reload(&mut self, text: String) -> Result<Applied, String> {
        let plan = self.check(text)?;
        Ok(self.apply(plan).await)
    }

    /// The times and sizes of `path` and of the `.wasm` files the running config names.
    fn stamps(&self, path: &Path) -> Vec<Option<(u64, std::time::SystemTime)>> {
        let mut out = vec![stamp(path)];
        for t in &self.applied.plugin {
            if let Some(file) = t.get("wasm").and_then(toml::Value::as_str) {
                out.push(stamp(&self.config_dir.join(file)));
            }
        }
        out
    }

    /// Everything that could be wrong, before anything changes.
    fn check(&self, text: String) -> Result<Plan, String> {
        // An empty file is valid TOML, but here it is a save caught half way (or a mistake):
        // applying it would stop every plugin.
        if text.trim().is_empty() {
            return Err("the file is empty".into());
        }
        let config: Config = toml::from_str(&text).map_err(|e| parse_error(&e, &text))?;
        let (plugins, errors) = plugin_instances(&config, &self.config_dir);
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        for (spec, _) in &plugins {
            let new = spec.factory.manifest().id.clone();
            if let Some(p) = self.plugins.get(&spec.id)
                && p.running.plugin() != new
            {
                return Err(format!(
                    "plugin {}: it ran {} and now names {new}. Give it a new `id`: what the \
                     old one saved (such as pairing keys) stays with that id",
                    spec.id,
                    p.running.plugin()
                ));
            }
        }
        #[cfg(feature = "plc-nodes")]
        let modbus = if same(&config.plc_nodes.modbus, &self.applied.plc_nodes.modbus) {
            None
        } else {
            Some(enbygg_plc_nodes::modbus::devices(&config.plc_nodes.modbus)?)
        };
        Ok(Plan {
            config,
            text,
            plugins: self.with_implicit(plugins),
            #[cfg(feature = "plc-nodes")]
            modbus,
        })
    }

    async fn apply(&mut self, plan: Plan) -> Applied {
        let mut out = Applied::default();
        let new = plan.config;

        // Plugins: by instance id.
        let mut wanted: BTreeMap<String, (InstanceSpec, String)> = plan
            .plugins
            .into_iter()
            .map(|(s, f)| (s.id.clone(), (s, f)))
            .collect();
        let gone: Vec<String> = self
            .plugins
            .keys()
            .filter(|id| !wanted.contains_key(*id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(p) = self.plugins.remove(&id) {
                p.running.stop().await;
                out.done
                    .push(format!("plugin {id} stopped (its section is gone)"));
            }
        }
        let storage = self.storage();
        for (id, (spec, fingerprint)) in std::mem::take(&mut wanted) {
            match self.plugins.get_mut(&id) {
                Some(p) if p.fingerprint == fingerprint && p.running.failed() => {
                    p.running.reconfigure(spec.factory, spec.config);
                    out.done.push(format!(
                        "plugin {id} started again (it had refused its settings)"
                    ));
                }
                Some(p) if p.fingerprint == fingerprint => {}
                Some(p) => {
                    p.running.reconfigure(spec.factory, spec.config);
                    p.fingerprint = fingerprint;
                    out.done
                        .push(format!("plugin {id} restarted with its new settings"));
                }
                None => {
                    let running = enbygg_plugin_host::start(&self.hass, spec, &storage);
                    self.plugins.insert(
                        id.clone(),
                        Plugin {
                            fingerprint,
                            running,
                        },
                    );
                    out.done.push(format!("plugin {id} started"));
                }
            }
        }

        // PLC nodes and the Modbus devices on their buses.
        #[cfg(feature = "plc-nodes")]
        let mut plc_kept = false;
        #[cfg(feature = "plc-nodes")]
        {
            let broker_changed = {
                let strip = |c: &crate::PlcNodesSection| {
                    let mut c = c.clone();
                    c.modbus.clear();
                    c
                };
                !same(&strip(&new.plc_nodes), &strip(&self.applied.plc_nodes))
            };
            match &self.plc {
                Some(plc) => {
                    if let Some(list) = plan.modbus {
                        let n = list.len();
                        plc.reconfigure_modbus(list);
                        out.done.push(format!(
                            "[[plc_nodes.modbus]]: {n} device(s) set; only the changed ones moved"
                        ));
                    }
                    if broker_changed {
                        plc_kept = true;
                        out.later.push(
                            "[plc_nodes] (other than its Modbus devices) applies at the next start"
                                .into(),
                        );
                    }
                }
                None if new.plc_nodes.enabled => {
                    // The broker that runs is the one the server started with: `[mqtt]` only
                    // changes at the next start.
                    let mut running = new.clone();
                    running.mqtt = self.applied.mqtt.clone();
                    match crate::start_plc_nodes(&self.hass, &running, &self.config_dir) {
                        Ok(plc) => {
                            self.plc = Some(plc);
                            out.done.push("PLC nodes started".into());
                        }
                        Err(e) => out.later.push(format!("[plc_nodes] could not start: {e}")),
                    }
                }
                None => {}
            }
        }

        // What can't change live yet.
        let old = &self.applied;
        // What runs now: the new config, except the parts that wait for the next start, which
        // stay as they run. So their warning comes again at each reload until they apply, and
        // the PLC nodes start with the broker that really runs.
        let mut running = new.clone();
        running.core = old.core.clone();
        running.http = old.http.clone();
        running.mqtt = old.mqtt.clone();
        running.history = old.history.clone();
        running.rules = old.rules.clone();
        running.demo = old.demo.clone();
        #[cfg(feature = "plc-nodes")]
        if plc_kept {
            let modbus = std::mem::take(&mut running.plc_nodes.modbus);
            running.plc_nodes = old.plc_nodes.clone();
            running.plc_nodes.modbus = modbus;
        }
        for (name, changed) in [
            ("[core]", !same(&new.core, &old.core)),
            ("[http]", !same(&new.http, &old.http)),
            ("[mqtt]", !same(&new.mqtt, &old.mqtt)),
            ("[history]", !same(&new.history, &old.history)),
            ("[rules]", !same(&new.rules, &old.rules)),
            ("[demo]", !same(&new.demo, &old.demo)),
        ] {
            if changed {
                out.later.push(format!(
                    "{name} changed: that part can't change live yet, so it applies at the next \
                     start"
                ));
            }
        }

        self.applied = running;
        self.applied_text = Some(plan.text);
        out
    }
}

/// A parse error by line and column, without quoting the line: it may hold a password.
pub(crate) fn parse_error(e: &toml::de::Error, text: &str) -> String {
    match e.span() {
        Some(span) => {
            let before = text.get(..span.start).unwrap_or(text);
            let line = before.matches('\n').count() + 1;
            let column = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            format!("line {line}, column {column}: {}", safe_message(e))
        }
        None => safe_message(e),
    }
}

/// The parser's message without the value it quotes for a wrong type or value: that value
/// can be a password written without quotes (`invalid type: integer `48151623``).
fn safe_message(e: &toml::de::Error) -> String {
    let m = e.message().trim();
    if !(m.starts_with("invalid type") || m.starts_with("invalid value")) {
        return m.to_string();
    }
    let mut out = String::new();
    let mut quoted = false;
    for c in m.chars() {
        if c == '`' {
            if !quoted {
                out.push_str("(value not shown)");
            }
            quoted = !quoted;
        } else if !quoted {
            out.push(c);
        }
    }
    out
}

fn same<T: serde::Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// The file's size and time of last change.
fn stamp(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

#[cfg(all(test, feature = "p1"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[demo]
enabled = false

[[plugin]]
use = "p1"
id = "a"
host = "127.0.0.1"
port = 1

[[plugin]]
use = "p1"
id = "b"
host = "127.0.0.1"
port = 2
"#;

    fn fingerprints(live: &Live) -> Vec<(String, String)> {
        live.plugins
            .iter()
            .map(|(id, p)| (id.clone(), p.fingerprint.clone()))
            .collect()
    }

    #[tokio::test]
    async fn only_what_changed_in_the_file_is_applied() {
        let dir = tempfile::tempdir().unwrap();
        let hass = Hass::new(enbygg_core::CoreConfig::default());
        enbygg_core::domains::setup(&hass);
        let config: Config = toml::from_str(BASE).unwrap();
        let mut live = Live::new(&hass, dir.path(), config.clone(), Some(BASE.into()), None);
        let (specs, errors) = plugin_instances(&config, dir.path());
        assert!(errors.is_empty());
        live.start_plugins(specs);
        let start = fingerprints(&live);
        assert_eq!(start.len(), 2);

        // Saving the same text does nothing.
        assert_eq!(live.change(BASE.into()).await.unwrap(), Applied::default());

        // One instance's port: only it restarts.
        let b_moved = BASE.replace("port = 2", "port = 3");
        let a = live.change(b_moved.clone()).await.unwrap();
        assert_eq!(a.done, ["plugin b restarted with its new settings"]);
        assert!(a.later.is_empty());
        let now = fingerprints(&live);
        assert_eq!(now[0], start[0]);
        assert_ne!(now[1], start[1]);

        // A mistake anywhere: nothing changes, and it says what is wrong.
        let broken = format!("{b_moved}\n[[plugin]]\nuse = \"nope\"\n");
        let e = live.change(broken).await.unwrap_err();
        assert!(e.contains("no built-in plugin \"nope\""), "{e}");
        let e = live
            .change(format!(
                "{b_moved}\n[[plc_nodes.modbus]]\nname = \"Lost\"\n"
            ))
            .await
            .unwrap_err();
        assert!(e.contains("plc_nodes.modbus"), "{e}");
        let e = live.change("[[plugin]\n".into()).await.unwrap_err();
        assert!(!e.is_empty());
        assert_eq!(fingerprints(&live), now);

        // A section removed stops its instance; a new one starts.
        let swapped = b_moved.replace("id = \"a\"", "id = \"c\"");
        let a = live.change(swapped.clone()).await.unwrap();
        assert_eq!(
            a.done,
            ["plugin a stopped (its section is gone)", "plugin c started"]
        );
        assert_eq!(live.plugins.keys().collect::<Vec<_>>(), ["b", "c"]);

        // What can't change live yet is named, not silently ignored.
        let a = live
            .change(format!("{swapped}\n[http]\nport = 8200\n"))
            .await
            .unwrap();
        assert!(a.done.is_empty());
        assert_eq!(a.later.len(), 1);
        assert!(a.later[0].starts_with("[http] changed"), "{:?}", a.later);

        // It still waits for the next start: the next change says so again, and what runs is
        // still the old port.
        let with_http = format!("{swapped}\n[http]\nport = 8200\n");
        let a = live
            .change(with_http.replace("port = 3", "port = 4"))
            .await
            .unwrap();
        assert_eq!(a.done, ["plugin b restarted with its new settings"]);
        assert!(
            a.later.iter().any(|l| l.starts_with("[http] changed")),
            "{:?}",
            a.later
        );
        assert_ne!(live.applied.http.port, 8200);
    }

    #[tokio::test]
    async fn a_mistake_is_placed_by_line_without_quoting_it() {
        let dir = tempfile::tempdir().unwrap();
        let hass = Hass::new(enbygg_core::CoreConfig::default());
        let config: Config = toml::from_str(BASE).unwrap();
        let mut live = Live::new(&hass, dir.path(), config, Some(BASE.into()), None);
        let e = live
            .change(format!(
                "{BASE}\n[[plugin]]\nuse = \"p1\"\npassword = \"hunter2\n"
            ))
            .await
            .unwrap_err();
        assert!(!e.contains("hunter2"), "{e}");
        assert!(e.starts_with("line 19,"), "{e}");
        // A number where text is wanted: the parser quotes the value, which isn't shown.
        let e = live
            .change(format!("[mqtt.users]\nzigbee2mqtt = 48151623\n{BASE}"))
            .await
            .unwrap_err();
        assert!(!e.contains("48151623"), "{e}");
        assert!(e.contains("invalid type"), "{e}");
    }

    #[tokio::test]
    async fn an_empty_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let hass = Hass::new(enbygg_core::CoreConfig::default());
        let config: Config = toml::from_str(BASE).unwrap();
        let mut live = Live::new(&hass, dir.path(), config, Some(BASE.into()), None);
        let e = live.change("\n  \n".into()).await.unwrap_err();
        assert!(e.contains("empty"), "{e}");
    }

    #[cfg(feature = "modbus")]
    #[tokio::test]
    async fn another_plugin_under_the_same_id_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let hass = Hass::new(enbygg_core::CoreConfig::default());
        enbygg_core::domains::setup(&hass);
        let config: Config = toml::from_str(BASE).unwrap();
        let mut live = Live::new(&hass, dir.path(), config.clone(), Some(BASE.into()), None);
        let (specs, _) = plugin_instances(&config, dir.path());
        live.start_plugins(specs);
        let e = live
            .change(BASE.replacen("use = \"p1\"", "use = \"modbus\"", 1))
            .await
            .unwrap_err();
        assert!(
            e.contains("plugin a: it ran p1 and now names modbus"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn reloading_the_same_text_starts_a_plugin_that_refused_its_settings() {
        let text = format!("{BASE}\n[[plugin]]\nuse = \"p1\"\nid = \"bad\"\n");
        let dir = tempfile::tempdir().unwrap();
        let hass = Hass::new(enbygg_core::CoreConfig::default());
        enbygg_core::domains::setup(&hass);
        let config: Config = toml::from_str(&text).unwrap();
        let mut live = Live::new(&hass, dir.path(), config.clone(), Some(text.clone()), None);
        let (specs, errors) = plugin_instances(&config, dir.path());
        assert!(errors.is_empty(), "{errors:?}");
        live.start_plugins(specs);
        // p1 with no host refuses its config.
        for _ in 0..100 {
            if live.plugins["bad"].running.failed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(live.plugins["bad"].running.failed());
        let a = live.reload(text).await.unwrap();
        assert_eq!(
            a.done,
            ["plugin bad started again (it had refused its settings)"]
        );
    }
}
