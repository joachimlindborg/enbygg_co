//! Philips Hue through a first-generation (round) Hue Bridge, over its local v1 API.
//!
//! ```toml
//! [[plugin]]
//! use = "hue-v1"
//! host = "192.168.1.30"
//! # key = "…"     # an application key the bridge already gave out, instead of the button
//! # poll = 5      # seconds between readings
//! ```
//!
//! The round bridge (model BSB001) got its last firmware in 2020 and only has the v1 API:
//! plain HTTP, no event stream. So the plugin polls. The square bridge has the newer API and
//! uses the `hue` plugin, which says so when it finds a round bridge.
//!
//! - `POST /api` with `{"devicetype": …}` returns a key once the link button was pressed
//!   (error 101 until then).
//! - `GET /api/<key>/lights`, `/sensors` and `/groups` read the bridge; rooms are read once a
//!   minute, lights and sensors every poll.
//! - `PUT /api/<key>/lights/<n>/state` controls a light.
//!
//! Errors come back as HTTP 200 with `[{"error": {"type": …}}]`; type 1 is a refused key.
//! The bridge handles a few requests a second at most, so only one is in flight at a time.

pub mod model;

use std::collections::{BTreeMap, HashMap};

use enbygg_plugin::entity::{Command, EntityDesc, EntityState};
use enbygg_plugin::{Ctx, Event, HttpRequest, Manifest, NetError, Plugin, Response, config_str};
use serde_json::{Value, json};

use model::{Bridge, Item};

const T_POLL: u32 = 1;
const T_PAIR: u32 = 2;
const PAIR_WINDOW_MS: i64 = 5 * 60_000;
const DEFAULT_POLL_S: u64 = 5;
const MAX_BACKOFF_MS: u64 = 60_000;
/// Rooms are read every this many polls.
const GROUPS_EVERY: u32 = 12;

#[derive(Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Pairing {
        until_ms: i64,
        asked: bool,
    },
    Running,
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
enum Pending {
    Pair,
    Lights,
    Sensors,
    Groups,
    Put { entity: String },
}

#[derive(Default)]
pub struct HueV1 {
    host: String,
    port: u16,
    key: Option<String>,
    /// The key is `key` from `enbygg.toml`, not one from pairing.
    configured: bool,
    phase: Phase,
    poll_ms: u64,
    backoff_ms: u64,
    next_request: u32,
    pending: HashMap<u32, Pending>,
    /// Polls since rooms were last read; `None` until they have been.
    since_groups: Option<u32>,
    /// Lights and sensors as last read; entities are only made once all three were read.
    bridge: Bridge,
    have: [bool; 3],
    descs: BTreeMap<String, (EntityDesc, Item)>,
    /// What was last published per entity: `None` while unavailable.
    shown: HashMap<String, Option<(EntityState, Option<String>)>>,
    online: bool,
    announced: bool,
}

impl Plugin for HueV1 {
    fn manifest() -> Manifest {
        Manifest::new(
            "hue-v1",
            "Philips Hue (first-generation bridge)",
            env!("CARGO_PKG_VERSION"),
        )
        .description("Philips Hue lights and sensors through a round, first-generation Hue Bridge")
        .network("{host}:{port=80}")
        .domains(&["light", "sensor", "binary_sensor"])
        .config("host", true, "the Hue Bridge's address")
        .config("port", false, "the bridge's HTTP port (default 80)")
        .config(
            "key",
            false,
            "an application key the bridge already gave out, instead of pressing its link button",
        )
        .config("poll", false, "seconds between readings (default 5)")
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if self.phase == Phase::Stopped {
            return;
        }
        match event {
            Event::Start { config, stored } => self.start(&config, stored.as_ref(), ctx),
            Event::Response { request, result } => {
                if let Some(p) = self.pending.remove(&request) {
                    self.response(p, result, ctx);
                }
            }
            Event::Timer { id: T_POLL } => self.poll(ctx),
            Event::Timer { id: T_PAIR } => self.request_key(ctx),
            Event::Command { entity, command } => self.command(&entity, &command, ctx),
            _ => {}
        }
    }
}

/// v1 keys ("usernames") are letters, digits and `-`; they go into the URL path.
fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 128 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl HueV1 {
    fn start(&mut self, config: &Value, stored: Option<&Value>, ctx: &mut Ctx) {
        let Some(host) = config_str(config, "host").filter(|h| !h.trim().is_empty()) else {
            self.stop(ctx, "set `host` to the Hue Bridge's address");
            return;
        };
        self.host = host.trim().to_string();
        self.port = config_str(config, "port")
            .and_then(|p| p.parse().ok())
            .unwrap_or(80);
        let secs = config_str(config, "poll")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_POLL_S);
        self.poll_ms = 1000 * secs.clamp(1, 3600);
        self.backoff_ms = self.poll_ms;
        self.key = stored
            .and_then(|s| s.get("key"))
            .and_then(Value::as_str)
            .filter(|k| valid_key(k))
            .map(str::to_string);
        if let Some(key) = config_str(config, "key").map(|k| k.trim().to_string()) {
            if !valid_key(&key) {
                self.stop(
                    ctx,
                    "`key` must be the bridge's application key: letters, digits and `-`, as \
                     the bridge gave it out",
                );
                return;
            }
            self.key = Some(key);
            self.configured = true;
        }
        if self.key.is_some() {
            self.phase = Phase::Running;
            self.poll(ctx);
        } else {
            self.pair(ctx);
        }
    }

    fn stop(&mut self, ctx: &mut Ctx, message: impl Into<String>) {
        self.phase = Phase::Stopped;
        ctx.all_unavailable();
        ctx.fail(message);
    }

    fn base(&self) -> String {
        if self.port == 80 {
            format!("http://{}/api", self.host)
        } else {
            format!("http://{}:{}/api", self.host, self.port)
        }
    }

    /// A request under `/api/<key>`, or `/api` itself for an empty `path` without a key.
    fn request(
        &mut self,
        ctx: &mut Ctx,
        p: Pending,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) {
        self.next_request = self.next_request.wrapping_add(1);
        let id = self.next_request;
        self.pending.insert(id, p);
        let url = match &self.key {
            Some(k) if !path.is_empty() => format!("{}/{k}{path}", self.base()),
            _ => self.base(),
        };
        let mut req = HttpRequest::new(method, url).header("Accept", "application/json");
        if let Some(b) = body {
            req = req.json(&b);
        }
        ctx.http(id, req);
    }

    // Pairing.

    fn pair(&mut self, ctx: &mut Ctx) {
        self.phase = Phase::Pairing {
            until_ms: ctx.now_ms() + PAIR_WINDOW_MS,
            asked: false,
        };
        self.request_key(ctx);
    }

    fn request_key(&mut self, ctx: &mut Ctx) {
        if !matches!(self.phase, Phase::Pairing { .. }) {
            return;
        }
        let body = json!({"devicetype": "enbygg#enbygg"});
        self.request(ctx, Pending::Pair, "POST", "", Some(body));
    }

    fn pair_reply(&mut self, result: Result<Response, NetError>, ctx: &mut Ctx) {
        let Phase::Pairing { until_ms, asked } = self.phase else {
            return;
        };
        let r = match result {
            Ok(r) => r,
            Err(e) => {
                ctx.warn(format!("{e}; retrying pairing in 30 s"));
                ctx.timer(T_PAIR, 30_000);
                return;
            }
        };
        let reply = r.json().unwrap_or(Value::Null);
        let key = reply
            .pointer("/0/success/username")
            .and_then(Value::as_str)
            .filter(|k| valid_key(k));
        if let Some(k) = key {
            self.key = Some(k.to_string());
            ctx.store(json!({"key": k}));
            ctx.info("paired with the Hue Bridge");
            self.phase = Phase::Running;
            self.poll(ctx);
            return;
        }
        if model::error(&reply).map(|e| e.0) == Some(101) {
            if !asked {
                ctx.notify(format!(
                    "press the round link button on the Hue Bridge at {} to pair it with enbygg",
                    self.host
                ));
            }
            self.phase = if ctx.now_ms() < until_ms {
                Phase::Pairing {
                    until_ms,
                    asked: true,
                }
            } else {
                // A new window asks again.
                ctx.warn("the link button was not pressed in time; asking again");
                Phase::Pairing {
                    until_ms: ctx.now_ms() + PAIR_WINDOW_MS,
                    asked: false,
                }
            };
            ctx.timer(T_PAIR, 2_000);
            return;
        }
        ctx.warn(format!(
            "unexpected pairing reply (HTTP {}): {}; retrying in 30 s",
            r.status,
            r.body.chars().take(200).collect::<String>()
        ));
        ctx.timer(T_PAIR, 30_000);
    }

    fn unauthorized(&mut self, ctx: &mut Ctx) {
        if self.configured {
            self.stop(
                ctx,
                format!(
                    "the Hue Bridge at {} refused the `key` in enbygg.toml: check that it is \
                     the bridge's application key (the API's `username`) and has not been \
                     deleted from the bridge",
                    self.host
                ),
            );
            return;
        }
        ctx.warn("the Hue Bridge refused enbygg's key; pairing again");
        self.key = None;
        ctx.store(json!({"key": null}));
        ctx.cancel_timer(T_POLL);
        self.pending.clear();
        self.lost(ctx);
        self.pair(ctx);
    }

    // Polling.

    fn poll(&mut self, ctx: &mut Ctx) {
        if self.phase != Phase::Running
            || self
                .pending
                .values()
                .any(|p| matches!(p, Pending::Lights | Pending::Sensors | Pending::Groups))
        {
            return;
        }
        self.request(ctx, Pending::Lights, "GET", "/lights", None);
    }

    fn next_poll(&mut self, ctx: &mut Ctx) {
        let after = if self.online {
            self.poll_ms
        } else {
            self.backoff_ms
        };
        ctx.timer(T_POLL, after);
    }

    /// Contact lost (or the key refused): everything unavailable, once.
    fn lost(&mut self, ctx: &mut Ctx) {
        if self.online {
            self.online = false;
            ctx.all_unavailable();
            for v in self.shown.values_mut() {
                *v = None;
            }
        }
    }

    fn failed(&mut self, why: String, ctx: &mut Ctx) {
        // Once when contact is lost, and once if the bridge can't be reached from the start.
        if self.online || (!self.announced && self.backoff_ms == self.poll_ms) {
            ctx.warn(format!(
                "lost contact with the Hue Bridge ({why}); trying again"
            ));
        }
        self.lost(ctx);
        self.next_poll(ctx);
        self.backoff_ms = (self.backoff_ms * 2).min(MAX_BACKOFF_MS.max(self.poll_ms));
    }

    fn response(&mut self, p: Pending, result: Result<Response, NetError>, ctx: &mut Ctx) {
        if p == Pending::Pair {
            self.pair_reply(result, ctx);
            return;
        }
        let reply = match &result {
            Ok(r) if r.ok() => r.json(),
            _ => None,
        };
        if let Some(v) = &reply
            && let Some((kind, description)) = model::error(v)
        {
            if kind == 1 {
                self.unauthorized(ctx);
                return;
            }
            if let Pending::Put { entity } = &p {
                self.command_failed(entity, &description, ctx);
                return;
            }
        }
        if let Pending::Put { entity } = p {
            match (&result, &reply) {
                (_, Some(v)) => {
                    self.bridge.applied(v);
                    self.publish(&entity, ctx);
                }
                (Ok(r), None) => self.command_failed(&entity, &format!("HTTP {}", r.status), ctx),
                (Err(e), None) => self.command_failed(&entity, &e.message, ctx),
            }
            return;
        }
        let Some(list) = reply.as_ref().and_then(model::numbered) else {
            let why = match result {
                Ok(r) if r.ok() => "an unexpected reply".to_string(),
                Ok(r) => format!("HTTP {}", r.status),
                Err(e) => e.message,
            };
            self.failed(why, ctx);
            return;
        };
        match p {
            Pending::Lights => {
                self.bridge.lights = list;
                self.have[0] = true;
                self.request(ctx, Pending::Sensors, "GET", "/sensors", None);
            }
            Pending::Sensors => {
                self.bridge.sensors = list;
                self.have[1] = true;
                match self.since_groups {
                    Some(n) if n + 1 < GROUPS_EVERY => {
                        self.since_groups = Some(n + 1);
                        self.read(ctx);
                    }
                    _ => self.request(ctx, Pending::Groups, "GET", "/groups", None),
                }
            }
            Pending::Groups => {
                self.bridge.groups = list;
                self.have[2] = true;
                self.since_groups = Some(0);
                self.read(ctx);
            }
            Pending::Pair | Pending::Put { .. } => {}
        }
    }

    /// A complete reading: entities added, renamed or removed, then states published.
    fn read(&mut self, ctx: &mut Ctx) {
        if self.have != [true; 3] {
            return;
        }
        let new = self.bridge.entities();
        for (k, (d, _)) in &new {
            if self.descs.get(k).map(|x| &x.0) != Some(d) {
                ctx.add_entity(d.clone());
            }
        }
        for k in self.descs.keys() {
            if !new.contains_key(k) {
                ctx.remove_entity(k);
                self.shown.remove(k);
            }
        }
        self.descs = new;
        if !self.online {
            self.online = true;
            self.backoff_ms = self.poll_ms;
            if self.announced {
                ctx.info("in contact with the Hue Bridge again");
            } else {
                self.announced = true;
                ctx.info(format!("connected, {} entities", self.descs.len()));
            }
        }
        let keys: Vec<String> = self.descs.keys().cloned().collect();
        for k in keys {
            self.publish(&k, ctx);
        }
        self.next_poll(ctx);
    }

    /// Publish an entity's state if it changed since it was last published.
    fn publish(&mut self, key: &str, ctx: &mut Ctx) {
        if !self.online {
            return;
        }
        let Some((_, item)) = self.descs.get(key) else {
            return;
        };
        let now = if self.bridge.reachable(item) {
            self.bridge.state(item)
        } else {
            None
        };
        // A button not pressed yet has no state: unknown, not unavailable.
        let now = match (now, item) {
            (None, Item::Button { .. }) if self.bridge.reachable(item) => {
                Some((EntityState::Text { value: None }, None))
            }
            (now, _) => now,
        };
        if self.shown.get(key) == Some(&now) {
            return;
        }
        match &now {
            Some((state, _)) => ctx.update(key, state.clone()),
            None => ctx.unavailable(key),
        }
        self.shown.insert(key.to_string(), now);
    }

    // Commands.

    fn command(&mut self, entity: &str, command: &Command, ctx: &mut Ctx) {
        let Some((desc, Item::Light { n })) = self.descs.get(entity).cloned() else {
            return;
        };
        if self.phase != Phase::Running || !self.online {
            ctx.warn(format!(
                "{}: not in contact with the bridge; command dropped",
                desc.name
            ));
            return;
        }
        let Some(light) = self.bridge.lights.get(&n) else {
            return;
        };
        let body = model::light_command(light, command);
        if body.as_object().is_some_and(|m| m.is_empty()) {
            return;
        }
        self.request(
            ctx,
            Pending::Put {
                entity: entity.to_string(),
            },
            "PUT",
            &format!("/lights/{n}/state"),
            Some(body),
        );
    }

    fn command_failed(&self, entity: &str, why: &str, ctx: &mut Ctx) {
        let name = self
            .descs
            .get(entity)
            .map_or(entity, |(d, _)| d.name.as_str());
        ctx.warn(format!("{name}: the bridge did not take a command: {why}"));
    }
}

enbygg_plugin::export!(HueV1);

#[cfg(test)]
mod tests;
