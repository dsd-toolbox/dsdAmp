//! Full-duplex Roon extension API client over MOO/1 and WebSocket.
//!
//! Runs a dedicated reader thread so inbound pings, pairing queries, registration changes,
//! and zone updates never block outgoing requests.

use crate::error::{Error, Result};
use crate::roon::moo::{MooMessage, Verb};
use crate::roon::store::TokenStore;
use crate::roon::ws::{self, WsEvent, WsReader, WsWriter};
use crate::upnp::plain;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// Extension identifier registered with Roon Core.
pub const EXTENSION_ID: &str = "io.github.dsd-toolbox.dsdamp";
/// Human-readable extension name shown under Roon Settings > Extensions.
pub const EXTENSION_NAME: &str = "dsdamp";
/// Default timeout for ordinary RPC requests.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Default read poll interval so the reader thread notices shutdown promptly.
const READ_POLL: Duration = Duration::from_millis(250);

/// Volume capabilities and state for one Roon output.
#[derive(Clone, Debug, PartialEq)]
pub struct RoonVolume {
    /// Volume type: `"number"`, `"db"`, or `"incremental"`.
    pub kind: String,
    /// Minimum allowed value, if reported.
    pub min: Option<f64>,
    /// Maximum allowed value, if reported.
    pub max: Option<f64>,
    /// Current volume value, if reported.
    pub value: Option<f64>,
    /// Step size, if reported.
    pub step: Option<f64>,
    /// Whether the output is currently muted.
    pub is_muted: bool,
}

impl RoonVolume {
    fn from_json(v: &Value) -> Option<RoonVolume> {
        let obj = v.as_object()?;
        let kind = obj.get("type").and_then(Value::as_str)?.to_owned();
        Some(RoonVolume {
            kind,
            min: obj.get("min").and_then(Value::as_f64),
            max: obj.get("max").and_then(Value::as_f64),
            value: obj.get("value").and_then(Value::as_f64),
            step: obj.get("step").and_then(Value::as_f64),
            is_muted: obj.get("is_muted").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// True if absolute numeric volume changes are supported.
    pub fn supports_absolute(&self) -> bool {
        matches!(self.kind.as_str(), "number" | "db")
    }
}

/// One output device belonging to a Roon zone.
#[derive(Clone, Debug, PartialEq)]
pub struct RoonOutput {
    /// Unique output identifier used for volume commands.
    pub output_id: String,
    /// Human-readable output name.
    pub display_name: String,
    /// Volume control metadata, absent when fixed volume.
    pub volume: Option<RoonVolume>,
}

impl RoonOutput {
    fn from_json(v: &Value) -> Option<RoonOutput> {
        let output_id = v.get("output_id").and_then(Value::as_str)?.to_owned();
        let display_name =
            v.get("display_name").and_then(Value::as_str).map(plain).unwrap_or_else(|| output_id.clone());
        let volume = v.get("volume").and_then(RoonVolume::from_json);
        Some(RoonOutput { output_id, display_name, volume })
    }
}

/// A Roon playback zone reported by `com.roonlabs.transport:2/subscribe_zones`.
#[derive(Clone, Debug, PartialEq)]
pub struct RoonZone {
    /// Unique zone identifier.
    pub zone_id: String,
    /// Human-readable zone name.
    pub display_name: String,
    /// Current transport state (`"playing"`, `"paused"`, `"loading"`, `"stopped"`).
    pub state: String,
    /// Outputs assigned to this zone (more than one when grouped).
    pub outputs: Vec<RoonOutput>,
    /// Whether pause is allowed by Roon on this zone.
    pub is_pause_allowed: bool,
    /// Whether next-track is allowed by Roon on this zone.
    pub is_next_allowed: bool,
}

impl RoonZone {
    fn from_json(v: &Value) -> Option<RoonZone> {
        let zone_id = v.get("zone_id").and_then(Value::as_str)?.to_owned();
        let display_name =
            v.get("display_name").and_then(Value::as_str).map(plain).unwrap_or_else(|| zone_id.clone());
        let state = v.get("state").and_then(Value::as_str).unwrap_or("stopped").to_owned();
        let outputs = v
            .get("outputs")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(RoonOutput::from_json).collect())
            .unwrap_or_default();
        let is_pause_allowed = v.get("is_pause_allowed").and_then(Value::as_bool).unwrap_or(true);
        let is_next_allowed = v.get("is_next_allowed").and_then(Value::as_bool).unwrap_or(false);
        Some(RoonZone { zone_id, display_name, state, outputs, is_pause_allowed, is_next_allowed })
    }

    /// Returns the first output in this zone that exposes non-fixed volume control.
    pub fn controllable_output(&self) -> Option<&RoonOutput> {
        self.outputs.iter().find(|o| o.volume.is_some())
    }
}

/// Core identity returned by `com.roonlabs.registry:1/info` and `register`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreInfo {
    /// Core UUID.
    pub core_id: String,
    /// Friendly Core name.
    pub display_name: String,
    /// Core version string.
    pub display_version: String,
}

/// Registration status events sent to the waiting caller.
#[derive(Debug)]
enum RegEvent {
    Registered(CoreInfo),
    Unregistered,
    Failed(String),
}

/// Shared state touched by the reader thread and callers. Never hold two locks at once.
#[derive(Debug)]
struct Shared {
    authority: String,
    paired_core_id: Mutex<Option<String>>,
    pairing_subs: Mutex<HashMap<u64, String>>,
    zones: Mutex<Vec<RoonZone>>,
    pending: Mutex<HashMap<u64, Sender<MooMessage>>>,
    register_req: Mutex<Option<(u64, Sender<RegEvent>)>>,
    zone_sub_req: AtomicU64,
    zone_sub_ready: Mutex<Option<Sender<()>>>,
    store_path: Option<PathBuf>,
    store: Mutex<TokenStore>,
    alive: AtomicBool,
    stop: AtomicBool,
}

impl Shared {
    fn update_zones_subscribed(&self, body: &Value) {
        let mut zones = self.zones.lock().unwrap_or_else(PoisonError::into_inner);
        zones.clear();
        if let Some(arr) = body.get("zones").and_then(Value::as_array) {
            zones.extend(arr.iter().filter_map(RoonZone::from_json));
        }
        zones.sort_by_key(|z| z.display_name.to_lowercase());
        drop(zones);
        if let Some(tx) = self.zone_sub_ready.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = tx.send(());
        }
    }

    fn update_zones_changed(&self, body: &Value) {
        let mut zones = self.zones.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(removed) = body.get("zones_removed").and_then(Value::as_array) {
            let ids: Vec<&str> = removed.iter().filter_map(Value::as_str).collect();
            zones.retain(|z| !ids.contains(&z.zone_id.as_str()));
        }
        if let Some(changed) = body.get("zones_changed").and_then(Value::as_array) {
            for z in changed.iter().filter_map(RoonZone::from_json) {
                if let Some(slot) = zones.iter_mut().find(|e| e.zone_id == z.zone_id) {
                    *slot = z;
                } else {
                    zones.push(z);
                }
            }
        }
        if let Some(added) = body.get("zones_added").and_then(Value::as_array) {
            for z in added.iter().filter_map(RoonZone::from_json) {
                if !zones.iter().any(|e| e.zone_id == z.zone_id) {
                    zones.push(z);
                }
            }
        }
        zones.sort_by_key(|z| z.display_name.to_lowercase());
    }

    fn handle_registered(&self, msg: &MooMessage) {
        let Some(body) = msg.json().ok().flatten() else {
            self.notify_reg(RegEvent::Failed("missing body in Registered reply".to_owned()));
            return;
        };
        let core_id = body.get("core_id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let display_name =
            body.get("display_name").and_then(Value::as_str).map(plain).unwrap_or_else(|| core_id.clone());
        let display_version =
            body.get("display_version").and_then(Value::as_str).map(plain).unwrap_or_default();
        if let Some(tok) = body.get("token").and_then(Value::as_str) {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            store.set_token(&core_id, tok);
            let snapshot = store.clone();
            drop(store);
            if let Some(path) = &self.store_path {
                let _ = snapshot.save(path);
            }
        }
        *self.paired_core_id.lock().unwrap_or_else(PoisonError::into_inner) = Some(core_id.clone());
        self.notify_reg(RegEvent::Registered(CoreInfo { core_id, display_name, display_version }));
    }

    fn handle_unregistered(&self) {
        let old_id = self.paired_core_id.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(id) = old_id {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            store.remove_token(&id);
            let snapshot = store.clone();
            drop(store);
            if let Some(path) = &self.store_path {
                let _ = snapshot.save(path);
            }
        }
        self.notify_reg(RegEvent::Unregistered);
    }

    fn notify_reg(&self, event: RegEvent) {
        if let Some((_, tx)) = self.register_req.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = tx.send(event);
        }
    }
}

/// A connected, paired Roon extension client.
#[derive(Debug)]
pub struct RoonClient {
    core: CoreInfo,
    shared: Arc<Shared>,
    writer: Arc<Mutex<WsWriter>>,
    next_id: AtomicU64,
    reader: Option<JoinHandle<()>>,
}

impl RoonClient {
    /// Connects to a Roon Core at `authority` (`host:port`), registers the extension, waits for
    /// pairing approval up to `pair_timeout`, and subscribes to zone updates.
    ///
    /// When `store_path` is `Some`, a saved pairing token is sent if available and any new
    /// token returned by the Core is persisted there.
    pub fn connect(
        authority: &str,
        store_path: Option<PathBuf>,
        pair_timeout: Duration,
    ) -> Result<RoonClient> {
        let store = match &store_path {
            Some(p) => TokenStore::load(p)?,
            None => TokenStore::default(),
        };
        let (ws_reader, ws_writer) = ws::connect(authority, "/api", REQUEST_TIMEOUT)?;
        ws_reader.set_read_timeout(Some(READ_POLL))?;

        let shared = Arc::new(Shared {
            authority: authority.to_owned(),
            paired_core_id: Mutex::new(None),
            pairing_subs: Mutex::new(HashMap::new()),
            zones: Mutex::new(Vec::new()),
            pending: Mutex::new(HashMap::new()),
            register_req: Mutex::new(None),
            zone_sub_req: AtomicU64::new(0),
            zone_sub_ready: Mutex::new(None),
            store_path,
            store: Mutex::new(store),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        });
        let writer = Arc::new(Mutex::new(ws_writer));
        let reader_thread = {
            let (s, w) = (Arc::clone(&shared), Arc::clone(&writer));
            std::thread::Builder::new()
                .name("dsdamp-roon-ws".to_owned())
                .spawn(move || reader_loop(ws_reader, &w, &s))?
        };
        let mut client = RoonClient {
            core: CoreInfo {
                core_id: String::new(),
                display_name: authority.to_owned(),
                display_version: String::new(),
            },
            shared,
            writer,
            next_id: AtomicU64::new(1),
            reader: Some(reader_thread),
        };

        // 1. Ask Core for its identity so we can look up any saved pairing token.
        let info_reply = client.request("com.roonlabs.registry:1/info", None, REQUEST_TIMEOUT)?;
        let info_json = info_reply.json()?.unwrap_or(Value::Null);
        let core_id = info_json.get("core_id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let saved_token = client
            .shared
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .token(&core_id)
            .map(str::to_owned);

        // 2. Register extension (waits for user to click Enable in Settings > Extensions if unpaired).
        let core = client.register(saved_token.as_deref(), pair_timeout)?;
        client.core = core;

        // 3. Subscribe to zone list updates.
        client.subscribe_zones(REQUEST_TIMEOUT)?;
        Ok(client)
    }

    /// The Core identity this client is paired with.
    pub fn core(&self) -> &CoreInfo {
        &self.core
    }

    /// The `host:port` authority of the Core.
    pub fn authority(&self) -> &str {
        &self.shared.authority
    }

    /// True while the WebSocket connection to the Core is still open.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// Snapshot of the zones reported by the Core, sorted by display name.
    pub fn zones(&self) -> Vec<RoonZone> {
        self.shared.zones.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Looks up the latest snapshot of a zone by `zone_id`.
    pub fn zone_by_id(&self, zone_id: &str) -> Option<RoonZone> {
        self.shared
            .zones
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|z| z.zone_id == zone_id)
            .cloned()
    }

    /// Selects a zone by case-insensitive display name, or the sole zone if `name` is `None`.
    pub fn find_zone(&self, name: Option<&str>) -> Result<RoonZone> {
        find_zone_among(&self.zones(), name)
    }

    /// Starts an `audioinput:1` playback session on `zone_or_output_id` and returns `session_id`.
    pub fn begin_session(&self, zone_or_output_id: &str, display_name: &str) -> Result<String> {
        let body = json!({
            "zone_or_output_id": zone_or_output_id,
            "display_name": display_name,
        });
        let reply = self.request("com.roonlabs.audioinput:1/begin_session", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: "audioinput begin_session".to_owned(), detail: reply.name });
        }
        let json = reply.json()?.unwrap_or(Value::Null);
        json.get("session_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("begin_session reply missing session_id".to_owned()))
    }

    /// Plays `media_url` inside an active `audioinput:1` session.
    pub fn play_audio_input(
        &self,
        session_id: &str,
        media_url: &str,
        title: &str,
        subtitle: &str,
    ) -> Result<()> {
        let body = json!({
            "session_id": session_id,
            "type": "channel",
            "slot": "play",
            "media_url": media_url,
            "info": {
                "is_seek_allowed": false,
                "is_pause_allowed": true,
                "one_line": { "line1": title },
                "two_line": { "line1": title, "line2": subtitle },
            }
        });
        let reply = self.request("com.roonlabs.audioinput:1/play", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: "audioinput play".to_owned(), detail: reply.name });
        }
        Ok(())
    }

    /// Ends an active `audioinput:1` session.
    pub fn end_session(&self, session_id: &str) -> Result<()> {
        let body = json!({ "session_id": session_id });
        let reply = self.request("com.roonlabs.audioinput:1/end_session", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: "audioinput end_session".to_owned(), detail: reply.name });
        }
        Ok(())
    }

    /// Sends a transport control action (`"play"`, `"pause"`, `"pauseall"`, `"stop"`, `"next"`, `"previous"`).
    pub fn control_transport(&self, zone_or_output_id: &str, control: &str) -> Result<()> {
        let body = json!({
            "zone_or_output_id": zone_or_output_id,
            "control": control,
        });
        let reply = self.request("com.roonlabs.transport:2/control", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: format!("transport {control}"), detail: reply.name });
        }
        Ok(())
    }

    /// Changes volume on one Roon output via `com.roonlabs.transport:2/change_volume`.
    /// `how` is `"absolute"`, `"relative"`, or `"relative_step"`.
    pub fn change_volume(&self, output_id: &str, how: &str, value: f64) -> Result<()> {
        let body = json!({
            "output_id": output_id,
            "how": how,
            "value": value,
        });
        let reply = self.request("com.roonlabs.transport:2/change_volume", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: "change_volume".to_owned(), detail: reply.name });
        }
        Ok(())
    }

    /// Mutes or unmutes one Roon output (`how`: `"mute"` or `"unmute"`).
    pub fn mute_output(&self, output_id: &str, how: &str) -> Result<()> {
        let body = json!({
            "output_id": output_id,
            "how": how,
        });
        let reply = self.request("com.roonlabs.transport:2/mute", Some(&body), REQUEST_TIMEOUT)?;
        if reply.name != "Success" {
            return Err(Error::Refused { action: "mute".to_owned(), detail: reply.name });
        }
        Ok(())
    }

    fn send_moo(&self, msg: &MooMessage) -> Result<()> {
        if !self.is_alive() {
            return Err(Error::OutputUnavailable("Roon Core disconnected".to_owned()));
        }
        let bytes = msg.encode()?;
        let mut w = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        w.send_binary(&bytes)
    }

    fn request(&self, name: &str, body: Option<&Value>, timeout: Duration) -> Result<MooMessage> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.shared.pending.lock().unwrap_or_else(PoisonError::into_inner).insert(id, tx);
        let msg = MooMessage::request(id, name, body)?;
        if let Err(e) = self.send_moo(&msg) {
            self.shared.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(reply) => Ok(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.shared.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                Err(Error::OutputUnavailable(format!("Roon Core timed out answering {name}")))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::OutputUnavailable("Roon Core disconnected".to_owned()))
            }
        }
    }

    fn register(&self, saved_token: Option<&str>, pair_timeout: Duration) -> Result<CoreInfo> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        *self.shared.register_req.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, tx));
        let mut payload = json!({
            "extension_id": EXTENSION_ID,
            "display_name": EXTENSION_NAME,
            "display_version": env!("CARGO_PKG_VERSION"),
            "publisher": "dsd-toolbox",
            "email": "dsdamp@users.noreply.github.com",
            "website": "https://github.com/dsd-toolbox/dsdamp",
            "required_services": [
                "com.roonlabs.transport:2",
                "com.roonlabs.audioinput:1"
            ],
            "optional_services": [],
            "provided_services": [
                "com.roonlabs.pairing:1",
                "com.roonlabs.ping:1"
            ]
        });
        if let Some(tok) = saved_token {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("token".to_owned(), Value::String(tok.to_owned()));
            }
        }
        let msg = MooMessage::request(id, "com.roonlabs.registry:1/register", Some(&payload))?;
        self.send_moo(&msg)?;
        match rx.recv_timeout(pair_timeout) {
            Ok(RegEvent::Registered(info)) => Ok(info),
            Ok(RegEvent::Unregistered) => Err(Error::Refused {
                action: "register".to_owned(),
                detail: "extension was disabled or unpaired in Roon Settings > Extensions".to_owned(),
            }),
            Ok(RegEvent::Failed(detail)) => Err(Error::Protocol(detail)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Refused {
                action: "pair".to_owned(),
                detail: "enable dsdamp in Roon Settings > Extensions and try again".to_owned(),
            }),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::OutputUnavailable("Roon Core disconnected while pairing".to_owned()))
            }
        }
    }

    fn subscribe_zones(&self, timeout: Duration) -> Result<()> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.shared.zone_sub_req.store(id, Ordering::Release);
        *self.shared.zone_sub_ready.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let body = json!({ "subscription_key": "1" });
        let msg = MooMessage::request(id, "com.roonlabs.transport:2/subscribe_zones", Some(&body))?;
        self.send_moo(&msg)?;
        match rx.recv_timeout(timeout) {
            Ok(()) => Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.shared.zone_sub_ready.lock().unwrap_or_else(PoisonError::into_inner).take();
                Err(Error::OutputUnavailable("timed out waiting for Roon zones".to_owned()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::OutputUnavailable("Roon Core disconnected".to_owned()))
            }
        }
    }
}

impl Drop for RoonClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        {
            let mut w = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = w.send_close();
            w.shutdown();
        }
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

/// Finds a zone in `all` by case-insensitive display name, or the only zone if `name` is `None`.
pub fn find_zone_among(all: &[RoonZone], name: Option<&str>) -> Result<RoonZone> {
    let names = || all.iter().map(|z| z.display_name.as_str()).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => {
            let mut matches = all.iter().filter(|z| z.display_name.eq_ignore_ascii_case(n));
            let Some(first) = matches.next() else {
                return Err(Error::NotFound(format!("Roon zone {n:?} (found: {})", names())));
            };
            if matches.next().is_some() {
                return Err(Error::NotFound(format!(
                    "Roon zone {n:?} is ambiguous; rename the zone in Roon (found: {})",
                    names()
                )));
            }
            Ok(first.clone())
        }
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no Roon zones available".to_owned())),
        None => Err(Error::NotFound(format!("several Roon zones, name one with --zone: {}", names()))),
    }
}

fn reader_loop(mut reader: WsReader, writer: &Mutex<WsWriter>, shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        match reader.read_event() {
            Ok(WsEvent::Ping(payload)) => {
                let mut w = writer.lock().unwrap_or_else(PoisonError::into_inner);
                if w.send_pong(&payload).is_err() {
                    break;
                }
            }
            Ok(WsEvent::Close) => break,
            Ok(WsEvent::Message(bytes)) => {
                if let Ok(msg) = crate::roon::moo::parse(&bytes) {
                    handle_message(msg, writer, shared);
                }
            }
            Err(Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    shared.alive.store(false, Ordering::Release);
    shared.pending.lock().unwrap_or_else(PoisonError::into_inner).clear();
    shared.register_req.lock().unwrap_or_else(PoisonError::into_inner).take();
    shared.zone_sub_ready.lock().unwrap_or_else(PoisonError::into_inner).take();
}

fn handle_message(msg: MooMessage, writer: &Mutex<WsWriter>, shared: &Shared) {
    match msg.verb {
        Verb::Request => handle_incoming_request(&msg, writer, shared),
        Verb::Continue | Verb::Complete => {
            let reg_id = shared
                .register_req
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .map(|(id, _)| *id);
            if Some(msg.request_id) == reg_id {
                match msg.name.as_str() {
                    "Registered" => shared.handle_registered(&msg),
                    "Unregistered" => shared.handle_unregistered(),
                    other => shared.notify_reg(RegEvent::Failed(format!("register reply: {other}"))),
                }
                if msg.verb == Verb::Complete {
                    shared.register_req.lock().unwrap_or_else(PoisonError::into_inner).take();
                }
                return;
            }
            let zone_id = shared.zone_sub_req.load(Ordering::Acquire);
            if zone_id != 0 && msg.request_id == zone_id {
                if let Some(body) = msg.json().ok().flatten() {
                    match msg.name.as_str() {
                        "Subscribed" => shared.update_zones_subscribed(&body),
                        "Changed" => shared.update_zones_changed(&body),
                        _ => {}
                    }
                }
                return;
            }
            let tx = {
                let mut map = shared.pending.lock().unwrap_or_else(PoisonError::into_inner);
                if msg.verb == Verb::Complete {
                    map.remove(&msg.request_id)
                } else {
                    map.get(&msg.request_id).cloned()
                }
            };
            if let Some(tx) = tx {
                let _ = tx.send(msg);
            }
        }
    }
}

fn handle_incoming_request(msg: &MooMessage, writer: &Mutex<WsWriter>, shared: &Shared) {
    let reply = match msg.name.as_str() {
        "com.roonlabs.ping:1/ping" => MooMessage::complete(msg.request_id, "Success", None),
        "com.roonlabs.pairing:1/get_pairing" => {
            let id = shared
                .paired_core_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_default();
            let body = json!({ "paired_core_id": id });
            MooMessage::complete(msg.request_id, "Success", Some(&body))
        }
        "com.roonlabs.pairing:1/subscribe_pairing" => {
            let key = msg
                .json()
                .ok()
                .flatten()
                .and_then(|v| v.get("subscription_key").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default();
            shared.pairing_subs.lock().unwrap_or_else(PoisonError::into_inner).insert(msg.request_id, key);
            let id = shared
                .paired_core_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_default();
            let body = json!({ "paired_core_id": id });
            MooMessage::continue_msg(msg.request_id, "Subscribed", Some(&body))
        }
        "com.roonlabs.pairing:1/unsubscribe_pairing" => {
            shared.pairing_subs.lock().unwrap_or_else(PoisonError::into_inner).remove(&msg.request_id);
            MooMessage::complete(msg.request_id, "Unsubscribed", None)
        }
        _ => MooMessage::complete(msg.request_id, "InvalidRequest", None),
    };
    if let Ok(r) = reply {
        if let Ok(bytes) = r.encode() {
            let mut w = writer.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = w.send_binary(&bytes);
        }
    }
}
