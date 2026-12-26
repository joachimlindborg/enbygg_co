//! Run a PLC node's logic over real MQTT on an ordinary computer: for the simulated node
//! (`examples/sim_node.rs`) and the tests. A real node does the same in its firmware, with real
//! pins and flash.

use std::time::Duration;

use enbygg_mqtt::Publish;
use enbygg_plc_node::{Clock, Input, Node, NodeConfig, Output, Stored, protocol};
use enbygg_rules::WallClock;
use tokio::sync::mpsc;

use crate::client::{self, BrokerConfig, Incoming};

/// What the node asks of its pins and flash.
pub enum Effect {
    SetPin(String, f64),
    Save(&'static str, serde_json::Value),
    Log(bool, String),
    /// The node asked to restart (the simulation goes on as it was).
    Reboot(String),
    /// The node asked to try these network settings.
    TrySettings(std::collections::BTreeMap<String, String>),
    /// A firmware update was fetched and checked: its bytes.
    Updated(Vec<u8>),
}

/// A simulated RS-485 bus: the answer to a frame, empty for silence.
pub type SimBus = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;

/// Start `config` on `broker`. Pin readings go in on the returned sender; what the node does to
/// its pins, flash and log comes out on `effects`. The first readings are `inputs`.
pub fn spawn(
    broker: BrokerConfig,
    config: NodeConfig,
    stored: Stored,
    inputs: Vec<(String, f64)>,
    effects: mpsc::UnboundedSender<Effect>,
) -> mpsc::UnboundedSender<(String, f64)> {
    spawn_with_bus(broker, config, stored, inputs, effects, None)
}

/// [`spawn`], with devices on the node's RS-485 bus answered by `bus`. Without one, nothing
/// answers.
pub fn spawn_with_bus(
    broker: BrokerConfig,
    config: NodeConfig,
    stored: Stored,
    inputs: Vec<(String, f64)>,
    effects: mpsc::UnboundedSender<Effect>,
    mut bus: Option<SimBus>,
) -> mpsc::UnboundedSender<(String, f64)> {
    let (pin_tx, mut pin_rx) = mpsc::unbounded_channel::<(String, f64)>();
    let (in_tx, mut in_rx) = mpsc::unbounded_channel();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let id = config.id.clone();
    let host = broker.host.clone();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<Input>();
    let filters = vec![
        protocol::topic(&id, "program"),
        protocol::topic(&id, "cmd"),
        protocol::topic(&id, "bus"),
        format!("{}/#", protocol::STATE_PREFIX),
    ];
    let started = tokio::time::Instant::now();
    let clock = move || Clock {
        mono_us: started.elapsed().as_micros() as i64,
        wall: WallClock {
            tod: 12 * 3_600_000_000,
            weekday: 3,
        },
    };
    let first: Vec<(&str, f64)> = inputs.iter().map(|(a, v)| (a.as_str(), *v)).collect();
    let (mut node, out) = Node::new(config, stored, &first, clock());
    tokio::spawn(client::run(broker, filters, in_tx, out_rx));
    tokio::spawn(async move {
        // Carries out what the node asked for; returns the bus's answers to hand back.
        let effects2 = effects.clone();
        // The simulated devices listen at the speed the bus was first opened at; when the port
        // is open at another (a search trying speeds), they do not hear and stay silent.
        let mut device_at = None;
        let mut port_at = None;
        let mut carry = |out: Vec<Output>| -> Vec<Vec<u8>> {
            let mut replies = Vec::new();
            for o in out {
                match o {
                    Output::Publish {
                        topic,
                        payload,
                        retain,
                    } => {
                        let _ = out_tx.send(Publish::new(&topic, payload).retain(retain));
                    }
                    Output::SetPin { addr, value } => {
                        let _ = effects.send(Effect::SetPin(addr, value));
                    }
                    Output::Save { key, data } => {
                        let _ = effects.send(Effect::Save(key, data));
                    }
                    Output::Log { warn, text } => {
                        let _ = effects.send(Effect::Log(warn, text));
                    }
                    Output::Subscribe(_) | Output::Unsubscribe(_) => {}
                    Output::BusOpen { baud, parity, .. } => {
                        port_at = Some((baud, parity));
                        device_at = device_at.or(port_at);
                    }
                    Output::BusSend { frame, .. } => {
                        let heard = port_at == device_at;
                        replies.push(
                            bus.as_mut()
                                .filter(|_| heard)
                                .map(|b| b(&frame))
                                .unwrap_or_default(),
                        );
                    }
                    Output::Reboot { reason } => {
                        let _ = effects.send(Effect::Reboot(reason));
                    }
                    Output::TrySettings { values } => {
                        let _ = effects.send(Effect::TrySettings(values));
                    }
                    Output::Update(u) => {
                        let (tx, host, fx) = (upd_tx.clone(), host.clone(), effects2.clone());
                        tokio::spawn(async move {
                            let result = fetch_update(&host, &u).await;
                            if let Ok(bytes) = &result {
                                let _ = fx.send(Effect::Updated(bytes.clone()));
                            }
                            let _ = tx.send(Input::UpdateDone {
                                result: result.map(|_| ()),
                            });
                        });
                    }
                }
            }
            replies
        };
        let mut replies = carry(out);
        loop {
            while let Some(frame) = replies.pop() {
                let more = carry(node.handle(Input::BusReply { frame }, clock()));
                replies.extend(more);
            }
            let wait = (node.next_deadline() - clock().mono_us).clamp(0, 60_000_000) as u64;
            let input = tokio::select! {
                m = in_rx.recv() => match m {
                    Some(Incoming::Connected) => Input::Connected,
                    Some(Incoming::Message(p)) => Input::Message { topic: p.topic, payload: p.payload },
                    Some(Incoming::Disconnected) => continue,
                    None => return,
                },
                p = pin_rx.recv() => match p {
                    Some((addr, value)) => Input::Pin { addr, value },
                    None => return,
                },
                Some(u) = upd_rx.recv() => u,
                _ = tokio::time::sleep(Duration::from_micros(wait)) => Input::Tick,
            };
            replies = carry(node.handle(input, clock()));
        }
    });
    pin_tx
}

/// Fetch a firmware update as the firmware does: plain HTTP from the broker's host, then the
/// size and SHA-256 the signed command gave.
async fn fetch_update(host: &str, u: &enbygg_plc_node::remote::Update) -> Result<Vec<u8>, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect((host, u.port))
        .await
        .map_err(|e| format!("cannot reach {host}:{}: {e}", u.port))?;
    let req = format!("GET {} HTTP/1.0\r\nHost: {host}\r\n\r\n", u.path);
    s.write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.map_err(|e| e.to_string())?;
    let split = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no HTTP answer")?;
    let head = String::from_utf8_lossy(&all[..split]).to_string();
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return Err(format!(
            "the server said {}",
            head.lines().next().unwrap_or("")
        ));
    }
    let body = all[split + 4..].to_vec();
    if body.len() != u.size as usize {
        return Err(format!("{} bytes came, not {}", body.len(), u.size));
    }
    if protocol::sha256_hex(&body) != u.sha256 {
        return Err("the SHA-256 does not match the signed one".into());
    }
    Ok(body)
}
