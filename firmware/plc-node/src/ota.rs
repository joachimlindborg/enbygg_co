//! Firmware updates over Wi-Fi (`partitions-ota.csv`: two app slots and otadata), and the trial
//! a new firmware is on until it reaches the broker.
//!
//! An update is fetched over plain HTTP from the broker's host into the slot not running, its
//! SHA-256 computed on the way and compared with the one in the signed `update` command; only
//! then is it made the boot slot. The bootloader is built with rollback on: the new firmware
//! starts "unverified", and [`Trial`] marks it valid once it reaches the broker, or marks it
//! invalid and restarts into the old one if it does not within [`TRIAL`]. A new firmware that
//! crashes before then is rolled back by the bootloader itself.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use enbygg_plc_node::remote::Update;
use esp_idf_svc::http::Method;
use esp_idf_svc::http::client::{Configuration, EspHttpConnection};
use esp_idf_svc::ota::{EspOta, SlotState};
use sha2::{Digest, Sha256};

/// The size of each app slot in `partitions-ota.csv`.
pub const SLOT_SIZE: u32 = 0x30_0000;
/// How long a new firmware has to reach the broker.
pub const TRIAL: Duration = Duration::from_secs(5 * 60);

/// What the download thread reports to the main loop.
pub enum Event {
    Progress(u32),
    Done(Result<(), String>),
}

/// The build's version from its app description (the git commit it was built from), which is
/// what enbygg reads from an update's image.
pub fn build_version() -> Option<String> {
    let ota = EspOta::new().ok()?;
    let v = ota.get_running_slot().ok()?.firmware?.version;
    Some(v.to_string()).filter(|v| !v.is_empty())
}

/// The running slot, as the node reports it (`ota_0`, `ota_1, new`), and whether this firmware
/// can take updates at all (it cannot when flashed without the OTA partition table).
pub fn slot() -> (Option<String>, bool) {
    let Ok(ota) = EspOta::new() else {
        return (None, false);
    };
    let running = ota.get_running_slot().ok().map(|s| {
        let label = s.label.to_string();
        match s.state {
            SlotState::Unverified => format!("{label}, new"),
            _ => label,
        }
    });
    let can_update = ota.get_update_slot().is_ok();
    (running, can_update)
}

/// Fetch `u` from `host` on its own thread, reporting on `events`.
pub fn spawn(host: String, u: Update, events: Sender<Event>) {
    let thread_events = events.clone();
    let spawned = std::thread::Builder::new()
        .name("ota".into())
        .stack_size(12 * 1024)
        .spawn(move || {
            let result = fetch(&host, &u, &thread_events);
            let _ = thread_events.send(Event::Done(result));
        });
    // Without the thread nothing would ever say the update ended, and the node would refuse
    // every later one as "already being fetched".
    if let Err(e) = spawned {
        let _ = events.send(Event::Done(Err(format!("cannot start the download: {e}"))));
    }
}

fn fetch(host: &str, u: &Update, events: &Sender<Event>) -> Result<(), String> {
    let e = |e: esp_idf_svc::sys::EspError| e.to_string();
    let url = format!("http://{host}:{}{}", u.port, u.path);
    let mut conn = EspHttpConnection::new(&Configuration {
        timeout: Some(Duration::from_secs(20)),
        buffer_size: Some(4096),
        ..Default::default()
    })
    .map_err(e)?;
    conn.initiate_request(Method::Get, &url, &[])
        .map_err(|err| format!("cannot fetch {url}: {err}"))?;
    conn.initiate_response().map_err(e)?;
    if conn.status() != 200 {
        return Err(format!("{url} answered {}", conn.status()));
    }
    let mut ota = EspOta::new().map_err(e)?;
    let mut update = ota
        .initiate_update_with_known_size(u.size as usize)
        .map_err(|err| format!("cannot start writing the other slot: {err}"))?;
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 4096];
    let mut done: u32 = 0;
    let mut last_report = Instant::now();
    loop {
        let n = match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                let _ = update.abort();
                return Err(format!("the download broke off after {done} bytes: {err}"));
            }
        };
        done = done.saturating_add(n as u32);
        if done > u.size {
            let _ = update.abort();
            return Err(format!("more than the {} bytes promised came", u.size));
        }
        sha.update(&buf[..n]);
        if let Err(err) = update.write(&buf[..n]) {
            let _ = update.abort();
            return Err(format!("writing the other slot failed: {err}"));
        }
        if last_report.elapsed() > Duration::from_secs(1) {
            last_report = Instant::now();
            let _ = events.send(Event::Progress(done));
        }
    }
    if done != u.size {
        let _ = update.abort();
        return Err(format!("{done} bytes came, not {}", u.size));
    }
    let got: String = sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != u.sha256 {
        let _ = update.abort();
        return Err("the SHA-256 does not match the signed one: not installed".into());
    }
    // Checks the image too, and makes it the boot slot.
    update
        .complete()
        .map_err(|err| format!("the image is not a valid app: {err}"))?;
    Ok(())
}

/// A new firmware's trial: confirmed when it reaches the broker, rolled back if it does not.
pub struct Trial {
    until: Option<Instant>,
}

impl Trial {
    /// Start one if this firmware is new (unverified).
    pub fn start() -> Self {
        let new = EspOta::new()
            .and_then(|o| o.get_running_slot())
            .is_ok_and(|s| s.state == SlotState::Unverified);
        if new {
            log::warn!(
                "this firmware is new: it is kept if it reaches the broker within {} minutes",
                TRIAL.as_secs() / 60
            );
        }
        Self {
            until: new.then(|| Instant::now() + TRIAL),
        }
    }

    /// The broker answered: keep this firmware.
    pub fn confirm(&mut self) -> Option<String> {
        self.until.take()?;
        match EspOta::new().and_then(|mut o| o.mark_running_slot_valid()) {
            Ok(()) => Some("the new firmware reached the broker: it is kept".into()),
            Err(e) => Some(format!("cannot keep the new firmware: {e}")),
        }
    }

    /// Call often: rolls back (and restarts) once the trial ran out.
    pub fn check(&mut self) {
        if self.until.is_some_and(|t| Instant::now() >= t) {
            log::error!("the new firmware did not reach the broker: going back to the old one");
            if let Ok(mut o) = EspOta::new() {
                let err = o.mark_running_slot_invalid_and_reboot();
                log::error!("cannot roll back: {err}");
            }
            self.until = None;
        }
    }
}
