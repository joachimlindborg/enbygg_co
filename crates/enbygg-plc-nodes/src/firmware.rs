//! Looking after nodes from enbygg: firmware updates over Wi-Fi (`plc_nodes.update_firmware`),
//! new Wi-Fi and broker settings (`plc_nodes.settings`), and restarts (`plc_nodes.command` with
//! `reboot`).
//!
//! An update is an ESP-IDF app image in `firmware/` next to `enbygg.toml`. enbygg reads its
//! version from the image, serves it over plain HTTP on its own port (8124 unless set), and sends
//! the node a signed `update` command with its size and SHA-256. The node fetches it from the
//! broker's host, refuses it unless the hash matches, and boots it on trial
//! (firmware/plc-node/README.md). Only images enbygg has offered are served, by their hash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use enbygg_core::service::{SupportsResponse, handler};
use enbygg_core::{Hass, ServiceError};
use enbygg_plc_node::protocol::{self, hide_secret};
use enbygg_plc_node::remote::SETTINGS;
use serde_json::{Map, Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::{PLATFORM, Shared, now_ms};

/// The port firmware images are served on, unless `[plc_nodes] firmware_port` says otherwise.
pub const DEFAULT_PORT: u16 = 8124;

/// Images offered to nodes, by SHA-256.
#[derive(Default)]
pub(crate) struct Images {
    by_hash: BTreeMap<String, Arc<Vec<u8>>>,
}

/// What an ESP-IDF app image says about itself.
#[derive(Debug, PartialEq, Eq)]
pub struct AppInfo {
    pub version: String,
    pub project: String,
}

/// Read the app description of an ESP-IDF app image: the image header (24 bytes) and the first
/// segment's header (8) come first, then `esp_app_desc_t`, which starts with its magic word.
pub fn app_info(image: &[u8]) -> Result<AppInfo, String> {
    const DESC: usize = 32;
    if image.first() != Some(&0xE9) {
        return Err("this is not an ESP32 app image (it does not start with 0xE9)".into());
    }
    let magic = image
        .get(DESC..DESC + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if magic != Some(0xABCD_5432) {
        return Err(
            "the image has no app description: is it a merged image? Use the app alone".into(),
        );
    }
    let text = |at: usize, len: usize| -> String {
        let b = image.get(DESC + at..DESC + at + len).unwrap_or_default();
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b[..end]).trim().to_string()
    };
    Ok(AppInfo {
        version: text(16, 32),
        project: text(48, 32),
    })
}

/// Serve offered images on `port`, for as long as enbygg runs.
pub(crate) async fn serve(shared: Shared, port: u16) {
    let listener = match TcpListener::bind(("0.0.0.0", port)).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("plc nodes: cannot serve firmware on port {port}: {e}");
            return;
        }
    };
    tracing::info!("plc nodes: firmware updates are served on port {port}");
    loop {
        let Ok((mut stream, peer)) = listener.accept().await else {
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut n = 0;
            while n < buf.len() && !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    stream.read(&mut buf[n..]),
                )
                .await
                {
                    Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
                    Ok(Ok(k)) => n += k,
                }
            }
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let image = head
                .starts_with("GET ")
                .then(|| path.strip_prefix("/firmware/")?.strip_suffix(".bin"))
                .flatten()
                .and_then(|hash| shared.lock().images.by_hash.get(hash).cloned());
            match image {
                Some(bytes) => {
                    tracing::info!("plc nodes: {peer} is fetching {path}");
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    if stream.write_all(head.as_bytes()).await.is_ok() {
                        let _ = stream.write_all(&bytes).await;
                    }
                }
                None => {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            }
            let _ = stream.shutdown().await;
        });
    }
}

fn text(data: &Map<String, Json>, key: &str) -> Option<String> {
    data.get(key)
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The image file for `node`: `file` from the service, or `<board>.bin`; only plain file names
/// in `dir`.
fn image_path(dir: &Path, file: Option<String>, board: &str) -> Result<PathBuf, String> {
    let name = file.unwrap_or_else(|| format!("{board}.bin"));
    if name.contains('/') || name.contains('\\') || name.starts_with('.') {
        return Err(format!("`{name}`: give a file name in {}", dir.display()));
    }
    Ok(dir.join(name))
}

pub(crate) fn register(hass: &Hass, shared: &Shared, dir: PathBuf, port: u16) {
    let s = shared.clone();
    hass.register_service(
        PLATFORM,
        "update_firmware",
        json!({
            "name": "Update firmware",
            "description": "Send a node new firmware over Wi-Fi: an app image from the firmware \
                            folder next to enbygg.toml. The node checks it against the signed \
                            hash and rolls back if the new firmware cannot reach the broker.",
            "fields": {
                "node": {"description": "The node's name or id", "required": true},
                "file": {"description": "The image's file name; <board>.bin if left out"},
            }
        }),
        SupportsResponse::Optional,
        handler(move |call| {
            let (s, dir) = (s.clone(), dir.clone());
            async move {
                let node = text(&call.data, "node")
                    .ok_or(ServiceError::Failed("node is required".into()))?;
                let fail = ServiceError::Failed;
                let (id, board) = {
                    let g = s.lock();
                    let id = g.find(&node).map_err(fail)?;
                    let board = g
                        .nodes
                        .get(&id)
                        .and_then(|n| n.hello["board"].as_str().map(str::to_string))
                        .unwrap_or_default();
                    (id, board)
                };
                let path = image_path(&dir, text(&call.data, "file"), &board).map_err(fail)?;
                let image = tokio::fs::read(&path)
                    .await
                    .map_err(|e| fail(format!("{}: {e}", path.display())))?;
                let info =
                    app_info(&image).map_err(|e| fail(format!("{}: {e}", path.display())))?;
                let sha256 = protocol::sha256_hex(&image);
                let size = image.len();
                let msg = json!({
                    "cmd": "update", "version": info.version, "port": port,
                    "path": format!("/firmware/{sha256}.bin"), "size": size, "sha256": sha256,
                });
                let mut g = s.lock();
                g.images.by_hash.insert(sha256.clone(), Arc::new(image));
                g.command(&id, msg).map_err(fail)?;
                tracing::info!(
                    "plc nodes: offering {node} firmware {} ({} KiB)",
                    info.version,
                    size / 1024
                );
                Ok(Some(json!({
                    "node": id, "file": path.display().to_string(), "version": info.version,
                    "project": info.project, "size": size, "sha256": sha256,
                })))
            }
        }),
    );
}

/// `plc_nodes.settings`: new Wi-Fi or broker settings for a node. Not tied to the firmware port.
pub(crate) fn register_settings(hass: &Hass, shared: &Shared) {
    let s = shared.clone();
    hass.register_service(
        PLATFORM,
        "settings",
        json!({
            "name": "Network settings",
            "description": "Change a node's Wi-Fi or broker settings. The node tries them and goes \
                            back to its old settings if the new ones do not reach the broker. \
                            Passwords travel hidden with the node's key.",
            "fields": SETTINGS.iter().map(|(k, _, _)| (k.to_string(), json!({}))).chain([("node".to_string(), json!({"required": true}))]).collect::<Map<_, _>>(),
        }),
        SupportsResponse::Optional,
        handler(move |call| {
            let s = s.clone();
            async move {
                let fail = ServiceError::Failed;
                let node = text(&call.data, "node").ok_or(fail("node is required".into()))?;
                let mut g = s.lock();
                let id = g.find(&node).map_err(fail)?;
                let key = g.key(&id);
                let nonce = format!("{}-{}", now_ms(), g.next_counter());
                let mut msg = json!({"cmd": "settings", "nonce": nonce});
                for (k, v) in &call.data {
                    if k == "node" {
                        continue;
                    }
                    let Some((_, _, secret)) = SETTINGS.iter().find(|(n, _, _)| n == k) else {
                        let names: Vec<&str> = SETTINGS.iter().map(|(n, _, _)| *n).collect();
                        return Err(fail(format!("`{k}` cannot be changed remotely; these can: {}", names.join(", "))));
                    };
                    let value = v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))
                        .ok_or_else(|| fail(format!("{k} must be text")))?;
                    msg[k] = json!(if *secret { hide_secret(&key, &nonce, &value) } else { value });
                }
                let sent: Vec<String> = call.data.keys().filter(|k| *k != "node").cloned().collect();
                g.command(&id, msg).map_err(fail)?;
                Ok(Some(json!({"node": id, "trying": sent})))
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start of an ESP-IDF app image with a version and project name.
    pub(crate) fn fake_image(version: &str, len: usize) -> Vec<u8> {
        let mut img = vec![0u8; len.max(256)];
        img[0] = 0xE9;
        img[32..36].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
        img[48..48 + version.len()].copy_from_slice(version.as_bytes());
        img[80..80 + 15].copy_from_slice(b"enbygg-plc-node");
        img
    }

    #[test]
    fn reads_the_version_from_an_app_image() {
        let info = app_info(&fake_image("0.3.0", 1000)).unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.project, "enbygg-plc-node");
        let mut merged = fake_image("0.3.0", 1000);
        merged[32] = 0;
        assert!(app_info(&merged).unwrap_err().contains("merged image"));
        assert!(app_info(b"PK\x03\x04").is_err());
    }

    #[test]
    fn only_plain_file_names_in_the_folder() {
        let dir = Path::new("/cfg/firmware");
        assert_eq!(
            image_path(dir, None, "waveshare-esp32s3-relay-1ch").unwrap(),
            dir.join("waveshare-esp32s3-relay-1ch.bin")
        );
        assert!(image_path(dir, Some("../enbygg.toml".into()), "b").is_err());
        assert!(image_path(dir, Some(".storage".into()), "b").is_err());
    }
}
