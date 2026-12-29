//! Plugins end to end: the host, real sockets, real TLS, and mock devices.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{any, get, patch, post};
use enbygg_core::{Context, CoreConfig, Hass};
use enbygg_plugin::{Ctx, ErrorKind, Event, Manifest, Plugin, entity};
use enbygg_plugin_host::{Factory, InstanceSpec, native, start};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::Digest;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;

fn new_hass() -> Hass {
    let h = Hass::new(CoreConfig::default());
    enbygg_core::domains::setup(&h);
    h
}

fn spec(id: &str, factory: Arc<dyn Factory>, config: Value) -> InstanceSpec {
    InstanceSpec {
        id: id.into(),
        factory,
        config,
    }
}

async fn until(hass: &Hass, id: &str, want: &str) {
    for _ in 0..500 {
        if hass.states().get(id).is_some_and(|s| s.state == want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{id} never became {want}: {:?}",
        hass.states().get(id).map(|s| s.state.clone())
    );
}

// P1 ------------------------------------------------------------------------------------------

fn telegram(import_kw: &str) -> Vec<u8> {
    let mut body = String::from("/ELL5\\253833635_A\r\n\r\n");
    for l in [
        "1-0:1.8.0(00006678.394*kWh)".to_string(),
        format!("1-0:1.7.0({import_kw}*kW)"),
        "1-0:2.7.0(0000.000*kW)".into(),
        "1-0:32.7.0(230.1*V)".into(),
    ] {
        body.push_str(&l);
        body.push_str("\r\n");
    }
    body.push('!');
    format!(
        "{body}{:04X}\r\n",
        enbygg_plugin_p1::dsmr::crc16(body.as_bytes())
    )
    .into_bytes()
}

/// A P1 reader: streams a telegram every 50 ms; each connection lasts `per_connection`
/// telegrams, so the plugin has to reconnect.
async fn p1_reader(per_connection: usize) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut n = 0u32;
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            for _ in 0..per_connection {
                n += 1;
                let kw = format!("{:04}.{:03}", 1, n % 1000);
                if sock.write_all(&telegram(&kw)).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    });
    port
}

async fn p1_scenario(factory: Arc<dyn Factory>) {
    let port = p1_reader(20).await;
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    start(
        &hass,
        spec(
            "p1-test",
            factory,
            json!({"host": "127.0.0.1", "port": port}),
        ),
        dir.path(),
    );

    until(&hass, "sensor.energy_import", "6678.394").await;
    until(&hass, "sensor.voltage_l1", "230.1").await;
    let e = hass.states().get("sensor.energy_import").unwrap();
    assert_eq!(e.attributes["unit_of_measurement"], "kWh");
    assert_eq!(e.attributes["state_class"], "total_increasing");
    assert_eq!(e.attributes["device_class"], "energy");
    let reg = hass.entities().get("sensor.energy_import").unwrap();
    assert_eq!(reg.platform, "p1");
    // All the meter's sensors are on one device.
    let meter = hass
        .devices()
        .get(reg.device_id.as_deref().unwrap())
        .unwrap();
    assert_eq!(meter.name.as_deref(), Some("Electricity meter"));
    let voltage = hass.entities().get("sensor.voltage_l1").unwrap();
    assert_eq!(voltage.device_id, reg.device_id);

    // The reader drops the connection after 20 telegrams: unavailable, then back.
    until(&hass, "sensor.power", "unavailable").await;
    for _ in 0..300 {
        if hass
            .states()
            .get("sensor.power")
            .is_some_and(|s| s.state != "unavailable")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the plugin did not reconnect");
}

#[tokio::test]
async fn p1_native_reads_a_meter_and_reconnects() {
    p1_scenario(native::<enbygg_plugin_p1::P1>()).await;
}

/// The same plugin, compiled to WebAssembly and run in the sandbox. Build it first with
/// `scripts/build-plugins.sh`.
#[cfg(feature = "wasm")]
#[tokio::test]
async fn p1_wasm_reads_a_meter_and_reconnects() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/wasm/enbygg_plugin_p1.wasm");
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!(
            "SKIPPED: {} not built (scripts/build-plugins.sh)",
            path.display()
        );
        return;
    };
    let wasm = enbygg_plugin_host::Wasm::load(&bytes).unwrap();
    assert_eq!(wasm.manifest().id, "p1");
    p1_scenario(Arc::new(wasm)).await;
}

// The sandbox ---------------------------------------------------------------------------------

/// Tries to reach a host its manifest does not list.
#[derive(Default)]
struct Sneaky;

static SNEAKY_RESULT: Mutex<Option<ErrorKind>> = Mutex::new(None);

impl Plugin for Sneaky {
    fn manifest() -> Manifest {
        Manifest::new("sneaky", "Sneaky", "1").network("{host}:80")
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        match event {
            Event::Start { .. } => ctx.connect(1, "127.0.0.1", 9, None),
            Event::Closed { error, .. } => *SNEAKY_RESULT.lock() = error.map(|e| e.kind),
            _ => {}
        }
    }
}

#[tokio::test]
async fn connections_outside_the_manifest_are_blocked() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    start(
        &hass,
        spec(
            "sneaky",
            native::<Sneaky>(),
            json!({"host": "example.invalid"}),
        ),
        dir.path(),
    );
    for _ in 0..200 {
        if let Some(k) = *SNEAKY_RESULT.lock() {
            assert_eq!(k, ErrorKind::NotPermitted);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no answer");
}

/// Panics the first time it starts.
#[derive(Default)]
struct Flaky;

static FLAKY_STARTS: AtomicU32 = AtomicU32::new(0);

impl Plugin for Flaky {
    fn manifest() -> Manifest {
        Manifest::new("flaky", "Flaky", "1").domains(&["sensor"])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if let Event::Start { .. } = event {
            ctx.add_entity(entity::sensor("x", "Flaky value"));
            if FLAKY_STARTS.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("first start fails");
            }
            ctx.set_number("x", Some(7.0));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_crashing_plugin_is_restarted() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    start(
        &hass,
        spec("flaky", native::<Flaky>(), json!({})),
        dir.path(),
    );
    // Restarted after the 5 s backoff (time is paused, so this is instant).
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if hass
            .states()
            .get("sensor.flaky_value")
            .is_some_and(|s| s.state == "7")
        {
            assert_eq!(FLAKY_STARTS.load(Ordering::SeqCst), 2);
            return;
        }
    }
    panic!(
        "not restarted: {:?}",
        hass.states().get("sensor.flaky_value")
    );
}

// Services -----------------------------------------------------------------------------------

/// Answers `echo.ask` after a second, with which instance it is and what it was asked.
#[derive(Default)]
struct Echo {
    who: String,
    waiting: Vec<(u32, Value)>,
}

impl Plugin for Echo {
    fn manifest() -> Manifest {
        Manifest::new("echo", "Echo", "1").service(
            "ask",
            "Say something back",
            &[("text", true, "what to say")],
        )
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        match event {
            Event::Start { config, .. } => {
                if config["fail"] == true {
                    ctx.fail("bad config");
                    return;
                }
                self.who = config["name"].as_str().unwrap_or("?").to_string();
            }
            Event::Call { call, data, .. } => {
                if data["text"] == "crash" {
                    panic!("asked to crash");
                }
                self.waiting.push((call, data));
                ctx.timer(1, 1_000);
            }
            Event::Timer { .. } => {
                for (call, data) in self.waiting.drain(..) {
                    let result = match data["text"].as_str() {
                        Some(t) => Ok(json!({"from": self.who, "text": t})),
                        None => Err("text is required".to_string()),
                    };
                    ctx.reply(call, result);
                }
            }
            _ => {}
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_that_waited_out_a_restart_is_turned_away() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let ask = |text: &str| {
        let hass = hass.clone();
        let data = json!({"text": text})
            .as_object()
            .cloned()
            .unwrap_or_default();
        async move {
            hass.call_service("echo", "ask", data, Context::default(), true)
                .await
                .map_err(|e| e.to_string())
        }
    };
    start(
        &hass,
        spec("echo-a", native::<Echo>(), json!({})),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Five quick crashes: the restart now waits 80 s.
    for backoff in [5, 10, 20, 40, 0] {
        let e = ask("crash").await.unwrap_err();
        assert!(e.contains("restarted"), "{e}");
        tokio::time::sleep(Duration::from_secs(backoff + 1)).await;
    }
    // Called during that wait: turned away once the plugin is back, not started 80 s late.
    let e = ask("late").await.unwrap_err();
    assert!(
        e.contains("was restarting") && e.contains("call again"),
        "{e}"
    );
    let r = ask("now").await.unwrap().unwrap();
    assert_eq!(r["text"], "now");
}

#[tokio::test(start_paused = true)]
async fn a_running_plugin_takes_a_new_config_and_stops_on_request() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let ask = |text: &str| {
        let hass = hass.clone();
        let data = json!({"text": text})
            .as_object()
            .cloned()
            .unwrap_or_default();
        async move {
            hass.call_service("echo", "ask", data, Context::default(), true)
                .await
                .map_err(|e| e.to_string())
                .map(|r| r.unwrap_or_default())
        }
    };
    let running = start(
        &hass,
        spec("echo-a", native::<Echo>(), json!({"name": "first"})),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ask("hi").await.unwrap()["from"], "first");

    // A new config restarts it with that config.
    running.reconfigure(native::<Echo>(), json!({"name": "second"}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ask("hi").await.unwrap()["from"], "second");

    // A config the plugin refuses stops it; the next good one starts it again.
    running.reconfigure(native::<Echo>(), json!({"fail": true}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let e = ask("hi").await.unwrap_err();
    assert!(e.contains("no echo plugin is running"), "{e}");
    running.reconfigure(native::<Echo>(), json!({"name": "third"}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ask("hi").await.unwrap()["from"], "third");

    // After a crash it waits 5 s to restart, but a new config starts it at once.
    let e = ask("crash").await.unwrap_err();
    assert!(e.contains("restarted"), "{e}");
    let t = tokio::time::Instant::now();
    running.reconfigure(native::<Echo>(), json!({"name": "fourth"}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ask("hi").await.unwrap()["from"], "fourth");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());

    // Stopped for good: its service goes, since no instance is left.
    running.stop().await;
    assert!(!hass.services().has("echo", "ask"));
}

#[tokio::test(start_paused = true)]
async fn plugin_services_reach_the_named_instance() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let ask = |data: Value| {
        let hass = hass.clone();
        async move {
            let data = data.as_object().cloned().unwrap_or_default();
            hass.call_service("echo", "ask", data, Context::default(), true)
                .await
        }
    };
    start(
        &hass,
        spec(
            "echo-a",
            native::<Echo>(),
            json!({"name": "Kitchen", "host": "10.0.0.1"}),
        ),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    // One instance: no need to say which.
    let one = ask(json!({"text": "hi"})).await.unwrap().unwrap();
    assert_eq!(one, json!({"from": "Kitchen", "text": "hi"}));

    start(
        &hass,
        spec("echo-b", native::<Echo>(), json!({"name": "Garage"})),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let e = ask(json!({"text": "hi"})).await.unwrap_err().to_string();
    assert!(e.contains("instance") && e.contains("Garage"), "{e}");
    // By name, by host, by id; the `instance` field is not passed on.
    for (name, from) in [
        ("garage", "Garage"),
        ("10.0.0.1", "Kitchen"),
        ("echo-b", "Garage"),
    ] {
        let r = ask(json!({"text": "x", "instance": name}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r, json!({"from": from, "text": "x"}), "{name}");
    }
    let e = ask(json!({"text": "x", "instance": "attic"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no echo plugin called `attic`"), "{e}");
    // The plugin's own errors come back as the call's error.
    let e = ask(json!({"instance": "Garage"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("text is required"), "{e}");
    // A crash fails the call instead of leaving it hanging, and the service is still there
    // after the restart.
    let e = ask(json!({"text": "crash", "instance": "Kitchen"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("restarted"), "{e}");
    tokio::time::sleep(Duration::from_secs(6)).await;
    let r = ask(json!({"text": "again", "instance": "Kitchen"}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["text"], "again");

    // An instance that stopped for good says so, and isn't listed among the running ones.
    start(
        &hass,
        spec(
            "echo-c",
            native::<Echo>(),
            json!({"name": "Attic", "fail": true}),
        ),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let e = ask(json!({"text": "x", "instance": "attic"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("`echo-c` has stopped"), "{e}");
    let e = ask(json!({"text": "x"})).await.unwrap_err().to_string();
    assert!(e.contains("Kitchen, Garage") && !e.contains("Attic"), "{e}");
    // A stopped instance with the same host as a running one doesn't hide the running one.
    start(
        &hass,
        spec(
            "echo-d",
            native::<Echo>(),
            json!({"host": "10.0.0.1", "fail": true}),
        ),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r = ask(json!({"text": "x", "instance": "10.0.0.1"}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["from"], "Kitchen");
}

/// Claims to offer `light.turn_on`.
#[derive(Default)]
struct Impostor;

impl Plugin for Impostor {
    fn manifest() -> Manifest {
        Manifest::new("light", "Not a light", "1").service("turn_on", "Mine now", &[])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if let Event::Call { call, .. } = event {
            ctx.reply(call, Ok(json!("hijacked")));
        }
    }
}

/// Claims a place in the rules engine's domain, which registers only after plugins start.
#[derive(Default)]
struct Squatter;

impl Plugin for Squatter {
    fn manifest() -> Manifest {
        Manifest::new("rules", "Not the rules", "1").service("reload", "Mine now", &[])
    }

    fn handle(&mut self, _event: Event, _ctx: &mut Ctx) {}
}

#[tokio::test(start_paused = true)]
async fn a_plugin_cannot_take_over_a_core_service() {
    let hass = new_hass();
    let before = hass.services().describe()["light"]["turn_on"].clone();
    assert!(!before.is_null());
    let dir = tempfile::tempdir().unwrap();
    start(
        &hass,
        spec("light", native::<Impostor>(), json!({})),
        dir.path(),
    );
    // `rules` has no services yet when plugins start; it is the server's all the same.
    start(
        &hass,
        spec("rules", native::<Squatter>(), json!({})),
        dir.path(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hass.services().describe()["light"]["turn_on"], before);
    assert!(hass.services().describe()["rules"].is_null());
}

// DIRIGERA over TLS ---------------------------------------------------------------------------

const TOKEN: &str = "tok-123";

struct Hub {
    devices: Mutex<Vec<Value>>,
    patches: Mutex<Vec<(String, Value)>>,
    token_attempts: AtomicU32,
    requests: AtomicU32,
    events: broadcast::Sender<Value>,
}

type S = State<Arc<Hub>>;

fn authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn authorize(State(m): S) -> axum::Json<Value> {
    m.requests.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({"code": "code-1"}))
}

async fn token(State(m): S, body: String) -> (StatusCode, String) {
    m.requests.fetch_add(1, Ordering::SeqCst);
    assert!(body.contains("code=code-1") && body.contains("code_verifier="));
    // The "button" is pressed before the third attempt.
    if m.token_attempts.fetch_add(1, Ordering::SeqCst) < 2 {
        return (StatusCode::FORBIDDEN, "Button not pressed".into());
    }
    (StatusCode::OK, json!({"access_token": TOKEN}).to_string())
}

async fn devices(State(m): S, h: HeaderMap) -> Result<axum::Json<Value>, StatusCode> {
    m.requests.fetch_add(1, Ordering::SeqCst);
    if !authed(&h) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(axum::Json(Value::Array(m.devices.lock().clone())))
}

async fn set(State(m): S, Path(id): Path<String>, h: HeaderMap, body: String) -> StatusCode {
    if !authed(&h) {
        return StatusCode::UNAUTHORIZED;
    }
    let v: Value = serde_json::from_str(&body).unwrap();
    let attrs = v[0]["attributes"].clone();
    m.patches.lock().push((id.clone(), attrs.clone()));
    for d in m.devices.lock().iter_mut() {
        if d["id"] == id.as_str() {
            for (k, val) in attrs.as_object().unwrap() {
                d["attributes"][k] = val.clone();
            }
        }
    }
    let _ = m
        .events
        .send(json!({"type": "deviceStateChanged", "data": {"id": id, "attributes": attrs}}));
    StatusCode::ACCEPTED
}

async fn ws(State(m): S, h: HeaderMap, up: WebSocketUpgrade) -> axum::response::Response {
    if !authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let rx = m.events.subscribe();
    up.on_upgrade(move |socket| pump(socket, rx))
}

async fn pump(mut socket: WebSocket, mut rx: broadcast::Receiver<Value>) {
    while let Ok(ev) = rx.recv().await {
        if socket
            .send(Message::Text(ev.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
    }
}

#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// A mock DIRIGERA hub on HTTPS with a fresh self-signed certificate. Returns the hub, its
/// port and the certificate's SHA-256 (hex).
async fn hub() -> (Arc<Hub>, u16, String) {
    let hub = Arc::new(Hub {
        devices: Mutex::new(vec![
            json!({"id": "L1", "deviceType": "light", "isReachable": true,
                   "attributes": {"customName": "Sofa lamp", "isOn": false, "lightLevel": 40,
                                  "colorTemperature": 2700, "colorTemperatureMin": 4000, "colorTemperatureMax": 2202},
                   "capabilities": {"canReceive": ["isOn", "lightLevel", "colorTemperature"]},
                   "room": {"id": "r1", "name": "Living room"}}),
            json!({"id": "M1", "deviceType": "motionSensor", "isReachable": true,
                   "attributes": {"customName": "Stairs motion", "isDetected": false, "batteryPercentage": 90}}),
        ]),
        patches: Mutex::new(Vec::new()),
        token_attempts: AtomicU32::new(0),
        requests: AtomicU32::new(0),
        events: broadcast::channel(64).0,
    });
    let app = Router::new()
        .route("/v1/oauth/authorize", get(authorize))
        .route("/v1/oauth/token", post(token))
        .route("/v1/devices", get(devices))
        .route("/v1/devices/{id}", patch(set))
        .route("/v1", any(ws))
        .with_state(hub.clone());

    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let der = cert.cert.der().clone();
    let fp: String = sha2::Sha256::digest(der.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let key = rustls::pki_types::PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (acceptor, app) = (acceptor.clone(), app.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = hyper_util::service::TowerToHyperService::new(app);
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .with_upgrades()
                    .await;
            });
        }
    });
    (hub, port, fp)
}

#[tokio::test]
async fn dirigera_native_pairs_controls_and_pins_over_tls() {
    dirigera_scenario(native::<enbygg_plugin_dirigera::Dirigera>()).await;
}

#[cfg(feature = "wasm")]
#[tokio::test]
async fn dirigera_wasm_pairs_controls_and_pins_over_tls() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/wasm/enbygg_plugin_dirigera.wasm");
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!(
            "SKIPPED: {} not built (scripts/build-plugins.sh)",
            path.display()
        );
        return;
    };
    dirigera_scenario(Arc::new(enbygg_plugin_host::Wasm::load(&bytes).unwrap())).await;
}

async fn dirigera_scenario(factory: Arc<dyn Factory>) {
    let (mock, port, fp) = hub().await;
    let dir = tempfile::tempdir().unwrap();
    let config = json!({"host": "127.0.0.1", "port": port});
    let hass = new_hass();
    start(
        &hass,
        spec("dirigera-test", factory.clone(), config.clone()),
        dir.path(),
    );

    // Pairing polls until the "button" is pressed, then the devices appear.
    until(&hass, "light.sofa_lamp", "off").await;
    until(&hass, "binary_sensor.stairs_motion", "off").await;
    until(&hass, "sensor.stairs_motion_battery", "90").await;
    assert_eq!(mock.token_attempts.load(Ordering::SeqCst), 3);

    // Each hub device is a device in the registry, and its room became an area.
    let lamp = hass.entities().get("light.sofa_lamp").unwrap();
    let device = hass
        .devices()
        .get(lamp.device_id.as_deref().unwrap())
        .unwrap();
    assert_eq!(device.name.as_deref(), Some("Sofa lamp"));
    assert_eq!(device.manufacturer.as_deref(), Some("IKEA of Sweden"));
    assert_eq!(device.area_id.as_deref(), Some("living_room"));
    let mut area = serde_json::Map::new();
    area.insert("area_id".into(), json!("living_room"));
    assert_eq!(
        hass.expand_target(&area),
        vec!["light.sofa_lamp".to_string()]
    );
    // The motion sensor and its battery share one device.
    let motion = hass.entities().get("binary_sensor.stairs_motion").unwrap();
    let battery = hass.entities().get("sensor.stairs_motion_battery").unwrap();
    assert_eq!(motion.device_id, battery.device_id);
    assert_ne!(motion.device_id, lamp.device_id);

    // Token and certificate are saved, readable by the owner only.
    let saved_path = dir.path().join("enbygg.plugin.dirigera-test");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&saved_path).unwrap()).unwrap();
    assert_eq!(saved, json!({"token": TOKEN, "certificate": fp}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Control: one request per attribute, in order; the state comes back over the events.
    let mut data = serde_json::Map::new();
    data.insert("entity_id".into(), json!("light.sofa_lamp"));
    data.insert("brightness_pct".into(), json!(100));
    hass.call_service("light", "turn_on", data, Context::new(None), false)
        .await
        .unwrap();
    until(&hass, "light.sofa_lamp", "on").await;
    for _ in 0..200 {
        if mock.patches.lock().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *mock.patches.lock(),
        [
            ("L1".to_string(), json!({"isOn": true})),
            ("L1".to_string(), json!({"lightLevel": 100}))
        ]
    );

    // Live events from the hub.
    let _ = mock.events.send(json!({"type": "deviceStateChanged", "data": {"id": "M1", "attributes": {"isDetected": true}}}));
    until(&hass, "binary_sensor.stairs_motion", "on").await;

    // A different hub (certificate) answering at the paired address is refused before any
    // request reaches it, and the plugin stops with a notice.
    let (other, other_port, _) = hub().await;
    let hass2 = new_hass();
    let mut notices = hass2.bus().subscribe_lossless();
    let config2 = json!({"host": "127.0.0.1", "port": other_port});
    start(&hass2, spec("dirigera-test", factory, config2), dir.path());
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ev = notices.recv().await.unwrap();
            if &*ev.event_type == "enbygg_plugin_notice" {
                return ev.data_json();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(notice["stopped"], true);
    assert!(
        notice["message"]
            .as_str()
            .unwrap()
            .contains("certificate changed")
    );
    assert_eq!(other.requests.load(Ordering::SeqCst), 0);
    assert!(hass2.states().get("light.sofa_lamp").is_none());
}

// MQTT ----------------------------------------------------------------------------------------

/// A stand-in for Zigbee2MQTT, speaking raw MQTT to the broker.
struct FakeZ2m {
    s: tokio::net::TcpStream,
    d: enbygg_mqtt::Decoder,
}

impl FakeZ2m {
    async fn connect(port: u16) -> FakeZ2m {
        use enbygg_mqtt::{Connect, Packet, QoS};
        let s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let mut z = FakeZ2m {
            s,
            d: enbygg_mqtt::Decoder::new(1 << 24),
        };
        z.send(Packet::Connect(Connect {
            username: Some("zigbee2mqtt".into()),
            password: Some(b"z2m-secret".to_vec()),
            ..Connect::new("zigbee2mqtt")
        }))
        .await;
        assert!(matches!(
            z.recv().await,
            Packet::ConnAck {
                code: enbygg_mqtt::ConnectCode::Accepted,
                ..
            }
        ));
        z.send(Packet::Subscribe {
            packet_id: 1,
            filters: vec![("zigbee2mqtt/+/set".into(), QoS::AtMostOnce)],
        })
        .await;
        assert!(matches!(z.recv().await, Packet::SubAck { .. }));
        z
    }

    async fn send(&mut self, p: enbygg_mqtt::Packet) {
        self.s.write_all(&p.to_bytes()).await.unwrap();
    }

    async fn recv(&mut self) -> enbygg_mqtt::Packet {
        use tokio::io::AsyncReadExt;
        let mut buf = [0u8; 4096];
        loop {
            if let Some(p) = self.d.next_packet().unwrap() {
                return p;
            }
            let n = tokio::time::timeout(Duration::from_secs(5), self.s.read(&mut buf))
                .await
                .expect("nothing from the broker")
                .unwrap();
            assert!(n > 0, "the broker closed the connection");
            self.d.push(&buf[..n]);
        }
    }

    async fn publish(&mut self, topic: &str, payload: &str, retain: bool) {
        let p = enbygg_mqtt::Publish::new(topic, payload.as_bytes().to_vec()).retain(retain);
        self.send(enbygg_mqtt::Packet::Publish(p)).await;
    }
}

async fn zigbee2mqtt_scenario(factory: Arc<dyn Factory>) {
    let broker = enbygg_mqtt_broker::Broker::start(enbygg_mqtt_broker::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        users: [
            ("zigbee2mqtt".to_string(), "z2m-secret".to_string()),
            ("enbygg".to_string(), "enbygg-secret".to_string()),
        ]
        .into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let port = broker.local_addr().port();

    // Zigbee2MQTT was there first: its device list is retained.
    let mut z2m = FakeZ2m::connect(port).await;
    let bulb = json!({"ieee_address": "0x0b57", "type": "Router", "friendly_name": "Kitchen bulb",
        "interview_completed": true, "supported": true,
        "definition": {"vendor": "IKEA", "model": "LED1836G9", "description": "TRADFRI bulb",
            "exposes": [
                {"type": "light", "features": [
                    {"type": "binary", "name": "state", "property": "state", "access": 7,
                     "value_on": "ON", "value_off": "OFF"},
                    {"type": "numeric", "name": "brightness", "property": "brightness",
                     "access": 7, "value_min": 0, "value_max": 254}]},
                {"type": "numeric", "name": "power", "property": "power", "access": 1, "unit": "W"}]}});
    let leak = json!({"ieee_address": "0x0c01", "type": "EndDevice", "friendly_name": "Badrum/Leak",
        "interview_completed": true, "supported": true,
        "definition": {"vendor": "Aqara", "model": "SJCGQ11LM", "description": "Water leak sensor",
            "exposes": [{"type": "binary", "name": "water_leak", "property": "water_leak",
                         "access": 1, "value_on": true, "value_off": false}]}});
    z2m.publish(
        "zigbee2mqtt/bridge/devices",
        &json!([bulb, leak]).to_string(),
        true,
    )
    .await;
    z2m.publish("zigbee2mqtt/bridge/state", r#"{"state":"online"}"#, true)
        .await;
    z2m.publish(
        "zigbee2mqtt/Kitchen bulb",
        r#"{"state":"OFF","brightness":10,"power":0.4}"#,
        true,
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let hass = new_hass();
    start(
        &hass,
        spec(
            "zigbee2mqtt",
            factory,
            json!({"port": port, "username": "enbygg", "password": "enbygg-secret"}),
        ),
        dir.path(),
    );
    until(&hass, "light.kitchen_bulb", "off").await;
    until(&hass, "sensor.kitchen_bulb_power", "0.4").await;
    let power = hass.states().get("sensor.kitchen_bulb_power").unwrap();
    assert_eq!(power.attributes["unit_of_measurement"], json!("W"));
    let entry = hass.entities().get("light.kitchen_bulb").unwrap();
    let dev = hass
        .devices()
        .get(entry.device_id.as_deref().unwrap())
        .unwrap();
    assert_eq!(dev.manufacturer.as_deref(), Some("IKEA"));
    z2m.publish("zigbee2mqtt/Badrum/Leak", r#"{"water_leak":true}"#, true)
        .await;
    until(&hass, "binary_sensor.leak_water_leak", "on").await;
    let s = hass.states().get("binary_sensor.leak_water_leak").unwrap();
    assert_eq!(s.attributes["device_class"], json!("moisture"));

    // Turning it on from enbygg reaches Zigbee2MQTT as a JSON command.
    let mut data = serde_json::Map::new();
    data.insert("entity_id".into(), json!("light.kitchen_bulb"));
    data.insert("brightness".into(), json!(128));
    hass.call_service("light", "turn_on", data, Context::new(None), false)
        .await
        .unwrap();
    let cmd = loop {
        if let enbygg_mqtt::Packet::Publish(p) = z2m.recv().await {
            break p;
        }
    };
    assert_eq!(cmd.topic, "zigbee2mqtt/Kitchen bulb/set");
    let body: Value = serde_json::from_slice(&cmd.payload).unwrap();
    assert_eq!(body, json!({"state": "ON", "brightness": 127}));
    z2m.publish(
        "zigbee2mqtt/Kitchen bulb",
        r#"{"state":"ON","brightness":127,"power":6.1}"#,
        true,
    )
    .await;
    until(&hass, "light.kitchen_bulb", "on").await;
    let s = hass.states().get("light.kitchen_bulb").unwrap();
    assert_eq!(s.attributes["brightness"], json!(128));

    // The bridge stops: everything it serves is unavailable.
    z2m.publish("zigbee2mqtt/bridge/state", r#"{"state":"offline"}"#, true)
        .await;
    until(&hass, "sensor.kitchen_bulb_power", "unavailable").await;
    z2m.publish("zigbee2mqtt/bridge/state", r#"{"state":"online"}"#, true)
        .await;
    until(&hass, "sensor.kitchen_bulb_power", "6.1").await;

    // The bulb is removed from Zigbee2MQTT: its entities go, the leak sensor stays.
    z2m.publish(
        "zigbee2mqtt/bridge/devices",
        &json!([leak]).to_string(),
        true,
    )
    .await;
    for _ in 0..500 {
        if hass.states().get("light.kitchen_bulb").is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hass.states().get("light.kitchen_bulb").is_none());
    assert!(hass.entities().get("light.kitchen_bulb").is_none());
    assert!(hass.states().get("sensor.kitchen_bulb_power").is_none());
    assert!(hass.states().get("binary_sensor.leak_water_leak").is_some());
}

#[tokio::test]
async fn zigbee2mqtt_native_reads_the_device_list() {
    zigbee2mqtt_scenario(native::<enbygg_plugin_zigbee2mqtt::Zigbee2Mqtt>()).await;
}

#[cfg(feature = "wasm")]
#[tokio::test]
async fn zigbee2mqtt_wasm_reads_the_device_list() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/wasm/enbygg_plugin_zigbee2mqtt.wasm");
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!(
            "SKIPPED: {} not built (scripts/build-plugins.sh)",
            path.display()
        );
        return;
    };
    let wasm = enbygg_plugin_host::Wasm::load(&bytes).unwrap();
    assert_eq!(wasm.manifest().id, "zigbee2mqtt");
    zigbee2mqtt_scenario(Arc::new(wasm)).await;
}

// Removing entities ----------------------------------------------------------------------------

/// Removes `old` at start, an entity it never added in this run.
#[derive(Default)]
struct Tidy;

impl Plugin for Tidy {
    fn manifest() -> Manifest {
        Manifest::new("tidy", "Tidy", "1").domains(&["sensor"])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if let Event::Start { .. } = event {
            ctx.remove_entity("old");
            ctx.add_entity(entity::sensor("new", "Thing"));
            ctx.set_number("new", Some(1.0));
        }
    }
}

#[tokio::test]
async fn a_plugin_can_remove_an_entry_an_earlier_run_left() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    // An earlier version made `old` with the name the new entity wants.
    let old = enbygg_core::registry::NewEntry {
        platform: "tidy".into(),
        unique_id: "tidy-a:old".into(),
        original_name: None,
        original_icon: None,
        device_class: None,
        entity_category: None,
        device_id: None,
    };
    hass.entities()
        .get_or_create("sensor", old, "thing", |_| false)
        .unwrap();
    start(
        &hass,
        spec("tidy-a", native::<Tidy>(), json!({})),
        dir.path(),
    );
    until(&hass, "sensor.thing", "1").await;
    assert!(
        hass.entities()
            .filter(|e| e.unique_id == "tidy-a:old")
            .is_empty()
    );
}

/// A switch named after its config, a sensor when `extra` is set; refuses `fail`.
#[derive(Default)]
struct Lamp;

impl Plugin for Lamp {
    fn manifest() -> Manifest {
        Manifest::new("lamp", "Lamp", "1").domains(&["switch", "sensor"])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        match event {
            Event::Start { config, .. } => {
                if config["fail"] == true {
                    ctx.fail("bad config");
                    return;
                }
                let name = config["name"].as_str().unwrap_or("Lamp");
                ctx.add_entity(entity::switch("a", name));
                ctx.set_on("a", Some(false));
                if config["extra"] == true {
                    ctx.add_entity(entity::sensor("b", "Lamp extra"));
                    ctx.set_number("b", Some(1.0));
                }
                ctx.entities_done();
            }
            Event::Command { entity, .. } => ctx.set_on(&entity, Some(true)),
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_new_config_renames_drops_and_reconnects_entities() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let running = start(
        &hass,
        spec(
            "lamp-a",
            native::<Lamp>(),
            json!({"name": "Lamp", "extra": true}),
        ),
        dir.path(),
    );
    until(&hass, "sensor.lamp_extra", "1").await;
    until(&hass, "switch.lamp", "off").await;

    // A new name shows under the same id; the sensor the new config doesn't have goes.
    running.reconfigure(native::<Lamp>(), json!({"name": "Hall lamp"}));
    for _ in 0..500 {
        if hass.states().get("sensor.lamp_extra").is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hass.states().get("sensor.lamp_extra").is_none());
    assert!(
        hass.entities()
            .filter(|e| e.unique_id == "lamp-a:b")
            .is_empty()
    );
    let s = hass.states().get("switch.lamp").unwrap();
    assert_eq!(s.attributes.get("friendly_name"), Some(&json!("Hall lamp")));

    // Refused, then started again: the switch still takes commands.
    running.reconfigure(native::<Lamp>(), json!({"fail": true}));
    tokio::time::sleep(Duration::from_millis(100)).await;
    running.reconfigure(native::<Lamp>(), json!({"name": "Hall lamp"}));
    until(&hass, "switch.lamp", "off").await;
    let data = json!({"entity_id": "switch.lamp"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    hass.call_service("switch", "turn_on", data, Context::default(), false)
        .await
        .unwrap();
    until(&hass, "switch.lamp", "on").await;
}

#[tokio::test]
async fn an_instance_given_another_plugin_drops_the_old_ones_services() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let running = start(&hass, spec("x", native::<Echo>(), json!({})), dir.path());
    for _ in 0..500 {
        if hass.services().has("echo", "ask") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hass.services().has("echo", "ask"));
    running.reconfigure(native::<Lamp>(), json!({}));
    until(&hass, "switch.lamp", "off").await;
    assert!(!hass.services().has("echo", "ask"));
}

#[tokio::test]
async fn an_entry_the_user_changed_is_kept_when_the_plugin_removes_it() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    // An earlier version made `old`, and the user put it in a room.
    let old = enbygg_core::registry::NewEntry {
        platform: "tidy".into(),
        unique_id: "tidy-a:old".into(),
        original_name: None,
        original_icon: None,
        device_class: None,
        entity_category: None,
        device_id: None,
    };
    let (id, _) = hass
        .entities()
        .get_or_create("sensor", old, "old_thing", |_| false)
        .unwrap();
    let patch = enbygg_core::registry::EntityPatch {
        area_id: Some(Some("kitchen".into())),
        ..Default::default()
    };
    hass.entities().update(id.as_str(), patch).unwrap();
    start(
        &hass,
        spec("tidy-a", native::<Tidy>(), json!({})),
        dir.path(),
    );
    until(&hass, "sensor.thing", "1").await;
    // The plugin asked for it to go, but the user's change isn't thrown away.
    let kept = hass.entities().get(id.as_str()).unwrap();
    assert_eq!(kept.area_id.as_deref(), Some("kitchen"));
}

/// Adds its sensor, sets it, then announces it again with a new name (a device whose firmware
/// version changed, say), as plugins that follow a device's announcements do.
#[derive(Default)]
struct Renamer;

impl Plugin for Renamer {
    fn manifest() -> Manifest {
        Manifest::new("renamer", "Renamer", "1").domains(&["sensor"])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        if let Event::Start { .. } = event {
            ctx.add_entity(entity::sensor("t", "Probe").unit("W"));
            ctx.set_number("t", Some(21.5));
            ctx.add_entity(entity::sensor("t", "Probe 2").unit("kW"));
        }
    }
}

#[tokio::test]
async fn an_entity_announced_again_mid_run_keeps_its_state() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let mut events = hass.bus().subscribe_lossless();
    start(
        &hass,
        spec("renamer-a", native::<Renamer>(), json!({})),
        dir.path(),
    );
    for _ in 0..500 {
        if hass
            .states()
            .get("sensor.probe")
            .is_some_and(|s| s.attributes.get("friendly_name") == Some(&json!("Probe 2")))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let s = hass.states().get("sensor.probe").unwrap();
    assert_eq!(s.attributes.get("friendly_name"), Some(&json!("Probe 2")));
    assert_eq!(s.state, "21.5");
    // The new unit, not the old one's.
    assert_eq!(s.attributes.get("unit_of_measurement"), Some(&json!("kW")));
    // It never vanished in between: rules would have seen it go and come back.
    while let Ok(e) = events.try_recv() {
        let d = e.data_json();
        if &*e.event_type == "state_changed" && d["entity_id"] == "sensor.probe" {
            assert!(!d["new_state"].is_null(), "{d}");
        }
    }
}

#[tokio::test]
async fn a_stopped_plugins_entities_can_be_deleted() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    let running = start(
        &hass,
        spec("tidy-b", native::<Tidy>(), json!({})),
        dir.path(),
    );
    until(&hass, "sensor.thing", "1").await;
    running.stop().await;
    for _ in 0..200 {
        if hass
            .states()
            .get("sensor.thing")
            .is_some_and(|s| s.attributes.get("restored") == Some(&json!(true)))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        hass.states().get("sensor.thing").unwrap().state,
        "unavailable"
    );
    assert!(hass.remove_entity("sensor.thing").is_ok());
}

static LEAVER_COMMANDS: AtomicU32 = AtomicU32::new(0);

/// A socket that, when switched, leaves and comes back as a door sensor with the same key: a
/// device re-paired as another kind.
#[derive(Default)]
struct Leaver;

impl Plugin for Leaver {
    fn manifest() -> Manifest {
        Manifest::new("leaver", "Leaver", "1").domains(&["switch", "binary_sensor"])
    }

    fn handle(&mut self, event: Event, ctx: &mut Ctx) {
        match event {
            Event::Start { .. } => {
                ctx.add_entity(entity::switch("s", "Socket"));
                ctx.set_on("s", Some(false));
            }
            Event::Command { entity, .. } if entity == "s" => {
                LEAVER_COMMANDS.fetch_add(1, Ordering::SeqCst);
                ctx.remove_entity("s");
                ctx.add_entity(entity::binary_sensor("s", "Socket", None));
                ctx.set_on("s", Some(true));
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_kept_entity_takes_no_commands_can_be_deleted_and_its_key_can_come_back() {
    let hass = new_hass();
    let dir = tempfile::tempdir().unwrap();
    start(
        &hass,
        spec("leaver-a", native::<Leaver>(), json!({})),
        dir.path(),
    );
    until(&hass, "switch.socket", "off").await;
    let patch = enbygg_core::registry::EntityPatch {
        area_id: Some(Some("kitchen".into())),
        ..Default::default()
    };
    hass.entities().update("switch.socket", patch).unwrap();
    let turn_on = || {
        let mut data = serde_json::Map::new();
        data.insert("entity_id".into(), json!("switch.socket"));
        hass.call_service("switch", "turn_on", data, Context::new(None), false)
    };
    let _ = turn_on().await;
    // The same key, as another kind, is a new entity.
    until(&hass, "binary_sensor.socket", "on").await;
    let s = hass.states().get("switch.socket").unwrap();
    assert_eq!(s.state, "unavailable");
    assert_eq!(s.attributes["restored"], true);
    assert_eq!(
        hass.entities()
            .get("switch.socket")
            .unwrap()
            .area_id
            .as_deref(),
        Some("kitchen")
    );
    // It takes no more commands …
    let _ = turn_on().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(LEAVER_COMMANDS.load(Ordering::SeqCst), 1);
    // … and the user can delete it.
    assert!(hass.remove_entity("switch.socket").is_ok());
    assert!(hass.entities().get("switch.socket").is_none());
}
