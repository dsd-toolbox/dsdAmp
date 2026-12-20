//! UPnP AV MediaRenderer devices: found with SSDP, controlled through AVTransport and
//! RenderingControl, and fed audio pulled from [`crate::http::MediaServer`].
//!
//! When the renderer's `ConnectionManager:GetProtocolInfo` lists the track's original format
//! (FLAC, WAV, DSF, or DFF, matching common MIME aliases), the original file is served directly
//! over HTTP without re-encoding (bit-perfect, immediate start). Otherwise the track is converted
//! to 24-bit FLAC at up to 192 kHz and served from a private temporary file.
//!
//! With a renderer that takes `SetNextAVTransportURI`, the next track is handed over while the
//! current one plays, so the renderer crosses to it without a gap. A renderer that refuses the
//! action, or stops instead of crossing, is remembered and every track starts afresh. DSD64 can
//! go as DoP in 24-bit FLAC when asked for ([`UpnpRenderer::with_dop`]).
//!
//! Volume belongs to the renderer's `RenderingControl` service; engine DSP gain and EQ are
//! bypassed (`engine_gain()` returns `false`).

use crate::dop;
use crate::encode::encode;
use crate::error::{Error, Result};
use crate::http::{self, MediaServer};
use crate::upnp::{self, didl_metadata, element_text, parse_clock, tags, tcp_reachable};
use crate::workdir::WorkDir;
use dsdamp_engine::player::{VOLUME_MAX_DB, VOLUME_MIN_DB};
use dsdamp_engine::renderer::{Delivery, OutputInfo, Progress, Renderer};
use dsdamp_engine::source::{Container, Encoding, Source, TrackInfo, khz};
use dsdamp_sink::pcm::Gain;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Maximum PCM sample rate when falling back to 24-bit FLAC encoding.
pub const MAX_RATE: u32 = 192_000;
/// SSDP search target for UPnP AV renderers.
pub const SEARCH_TARGET: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
const AV_TRANSPORT_PREFIX: &str = "urn:schemas-upnp-org:service:AVTransport:";
const RENDERING_CONTROL_PREFIX: &str = "urn:schemas-upnp-org:service:RenderingControl:";
const CONNECTION_MANAGER_PREFIX: &str = "urn:schemas-upnp-org:service:ConnectionManager:";
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long fetching the descriptions of the renderers that answered may take, in all.
const FETCH_DEADLINE: Duration = Duration::from_secs(10);
/// Descriptions fetched at once.
const FETCH_WORKERS: usize = 8;
/// How often the renderer is polled for state and position.
const POLL_EVERY: Duration = Duration::from_secs(1);
/// How long a renderer may take to start playing a track.
const START_GRACE: Duration = Duration::from_secs(30);
/// Maximum number of sink protocol entries accepted from `GetProtocolInfo`.
const MAX_PROTOCOL_ENTRIES: usize = 512;
/// Maximum byte length accepted for a single protocol entry.
const MAX_PROTOCOL_ENTRY_LEN: usize = 512;
/// Maximum number of `<service>` blocks scanned in one device description.
const MAX_SERVICES: usize = 64;

/// A UPnP service type and its validated control path on the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEndpoint {
    /// Full service type URN, e.g. `urn:schemas-upnp-org:service:AVTransport:1`.
    pub service_type: String,
    /// Control path starting with `/`, guaranteed free of control characters and spaces.
    pub control_url: String,
}

/// A UPnP AV MediaRenderer on the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpnpDevice {
    /// The renderer's friendly name.
    pub name: String,
    /// The renderer's model name, if advertised.
    pub model: String,
    /// `host:port` of the renderer's HTTP/SOAP services.
    pub authority: String,
    /// Unique device id (`UDN`, stripped of any `uuid:` prefix).
    pub uuid: String,
    /// The required AVTransport service endpoint.
    pub av_transport: ServiceEndpoint,
    /// Optional RenderingControl service endpoint (for volume and mute).
    pub rendering_control: Option<ServiceEndpoint>,
    /// Optional ConnectionManager service endpoint (for `GetProtocolInfo`).
    pub connection_manager: Option<ServiceEndpoint>,
}

/// One `http-get` sink entry returned by `ConnectionManager:GetProtocolInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolEntry {
    /// Content format token (MIME type, possibly with parameters) as advertised by the renderer.
    pub content_format: String,
    /// Lowercase base MIME type (without `;...` parameters) for alias matching.
    pub base_mime: String,
}

/// Resolves a UPnP `controlURL` against `authority` and optional `url_base_path`.
///
/// Rejects URLs containing control characters or spaces, non-HTTP schemes, and absolute URLs
/// pointing to a different host or port than `authority`.
pub fn resolve_control_url(raw: &str, authority: &str, url_base_path: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    if raw.starts_with("http://") {
        let u = http::parse_url(raw)?;
        return (u.authority == authority).then_some(u.path);
    }
    if raw.contains("://") {
        return None;
    }
    if raw.starts_with('/') {
        return Some(raw.to_owned());
    }
    let base = url_base_path.trim_end_matches('/');
    if base.is_empty() || base == "/" {
        Some(format!("/{raw}"))
    } else if base.starts_with('/') {
        Some(format!("{base}/{raw}"))
    } else {
        Some(format!("/{base}/{raw}"))
    }
}

/// Reads a UPnP MediaRenderer device description XML.
///
/// Requires `UDN`, a friendly (or room) name, and an `AVTransport` service with a valid
/// same-host control URL.
pub fn parse_description(xml: &str, authority: &str) -> Option<UpnpDevice> {
    let name = element_text(xml, "friendlyName").or_else(|| element_text(xml, "roomName"))?;
    let name = name.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let uuid = element_text(xml, "UDN")?.trim().trim_start_matches("uuid:").to_owned();
    if uuid.is_empty() {
        return None;
    }
    let model = element_text(xml, "modelName").unwrap_or_default().trim().to_owned();
    let url_base_path = element_text(xml, "URLBase")
        .and_then(|base| http::parse_url(base.trim()))
        .filter(|u| u.authority == authority)
        .map(|u| u.path)
        .unwrap_or_default();

    let (mut av_transport, mut rendering_control, mut connection_manager) = (None, None, None);
    let services = tags(xml, "service");
    for (i, &(_, after)) in services.iter().take(MAX_SERVICES).enumerate() {
        let limit = services.get(i + 1).map_or(xml.len(), |&(_, next)| next);
        let block = &xml[after..limit];
        let block = block.find("</service>").map_or(block, |end| &block[..end]);
        let Some(stype) = element_text(block, "serviceType") else { continue };
        let stype = stype.trim().to_owned();
        let Some(raw_ctrl) = element_text(block, "controlURL") else { continue };
        let Some(control_url) = resolve_control_url(&raw_ctrl, authority, &url_base_path) else { continue };
        let ep = ServiceEndpoint { service_type: stype.clone(), control_url };
        if av_transport.is_none() && stype.starts_with(AV_TRANSPORT_PREFIX) {
            av_transport = Some(ep);
        } else if rendering_control.is_none() && stype.starts_with(RENDERING_CONTROL_PREFIX) {
            rendering_control = Some(ep);
        } else if connection_manager.is_none() && stype.starts_with(CONNECTION_MANAGER_PREFIX) {
            connection_manager = Some(ep);
        }
    }

    Some(UpnpDevice {
        name,
        model,
        authority: authority.to_owned(),
        uuid,
        av_transport: av_transport?,
        rendering_control,
        connection_manager,
    })
}

/// Parses the comma-separated `Sink` list from `ConnectionManager:GetProtocolInfo`.
///
/// Only `http-get` entries are kept. Length and entry count are bounded for untrusted replies.
pub fn parse_protocol_info(sink: &str) -> Vec<ProtocolEntry> {
    let mut out = Vec::new();
    for item in sink.split(',').take(MAX_PROTOCOL_ENTRIES) {
        let item = item.trim();
        if item.is_empty() || item.len() > MAX_PROTOCOL_ENTRY_LEN {
            continue;
        }
        let mut parts = item.splitn(4, ':');
        let (Some(proto), Some(_net), Some(content), Some(_info)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !proto.eq_ignore_ascii_case("http-get") {
            continue;
        }
        let content_format = content.trim();
        let base_mime = content_format.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        if base_mime.is_empty() || content_format.chars().any(|c| c.is_control() || c == ' ') {
            continue;
        }
        out.push(ProtocolEntry { content_format: content_format.to_owned(), base_mime });
    }
    out
}

/// MIME aliases accepted for each original container format.
fn container_mime_aliases(container: Container) -> &'static [&'static str] {
    match container {
        Container::Flac => &["audio/flac", "audio/x-flac"],
        Container::Wav => &["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"],
        Container::Dsf => &["audio/dsf", "audio/x-dsf", "audio/dsd"],
        Container::Dff => &["audio/dff", "audio/x-dff", "audio/dsdiff"],
        _ => &[],
    }
}

/// File extension and canonical MIME type for each container.
fn container_defaults(container: Container) -> Option<(&'static str, &'static str)> {
    match container {
        Container::Flac => Some(("flac", "audio/flac")),
        Container::Wav => Some(("wav", "audio/wav")),
        Container::Dsf => Some(("dsf", "audio/dsf")),
        Container::Dff => Some(("dff", "audio/dff")),
        _ => None,
    }
}

/// Picks the renderer's advertised MIME token matching `container`, if supported.
///
/// When `entries` is empty (e.g. `GetProtocolInfo` failed or is absent), FLAC and WAV are
/// served directly and DSD containers fall back to 24-bit FLAC.
pub fn match_container_mime(entries: &[ProtocolEntry], container: Container) -> Option<String> {
    if entries.is_empty() {
        return match container {
            Container::Flac => Some("audio/flac".to_owned()),
            Container::Wav => Some("audio/wav".to_owned()),
            _ => None,
        };
    }
    let aliases = container_mime_aliases(container);
    for alias in aliases {
        if let Some(entry) = entries.iter().find(|e| e.base_mime == *alias) {
            return Some(entry.content_format.clone());
        }
    }
    None
}

/// Maps engine volume in decibels (`VOLUME_MIN_DB..=VOLUME_MAX_DB`) linearly in dB to `0..=100`.
pub fn db_to_percent(db: f32) -> u8 {
    if !db.is_finite() {
        return 100;
    }
    let span = VOLUME_MAX_DB - VOLUME_MIN_DB;
    if span <= 0.0 {
        return 100;
    }
    let norm = ((db - VOLUME_MIN_DB) / span).clamp(0.0, 1.0);
    (norm * 100.0).round() as u8
}

/// Finds UPnP AV MediaRenderers that answer within `wait`, sorted by friendly name.
///
/// Only description URLs pointing to the sender's LAN address are fetched, in parallel under
/// one 10 s deadline. Devices without an `AVTransport` service are skipped.
pub fn discover(wait: Duration) -> Result<Vec<UpnpDevice>> {
    let urls: Vec<http::HttpUrl> =
        upnp::search(SEARCH_TARGET, wait)?.iter().filter_map(upnp::SsdpReply::trusted_location).collect();
    let mut found: Vec<UpnpDevice> = Vec::new();
    for (url, body) in upnp::fetch_bodies(&urls, Instant::now() + FETCH_DEADLINE, TIMEOUT, FETCH_WORKERS) {
        if let Some(d) = parse_description(&body, &url.authority) {
            if !found.iter().any(|f| f.uuid == d.uuid) {
                found.push(d);
            }
        }
    }
    found.sort_by_key(|a| a.name.to_lowercase());
    Ok(found)
}

/// The renderer named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find(name: Option<&str>, wait: Duration) -> Result<UpnpDevice> {
    find_among(&discover(wait)?, name)
}

/// The renderer in `all` named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find_among(all: &[UpnpDevice], name: Option<&str>) -> Result<UpnpDevice> {
    let names = || all.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => all
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(n))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("{n:?} (found: {})", names()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no UPnP renderer answered".to_owned())),
        None => Err(Error::NotFound(format!("several UPnP renderers, name one with --device: {}", names()))),
    }
}

/// How [`UpnpRenderer`] checks the control port. Tests replace it to avoid OS connect timers.
type Probe = fn(&str, Duration) -> Result<()>;

#[derive(Debug)]
struct Current {
    url: String,
    /// Temporary encoded file owned by this renderer; `None` when serving the original file directly.
    owned_file: Option<PathBuf>,
    started: Instant,
    seen_playing: bool,
    paused: bool,
    position: Duration,
    polled: Instant,
    /// What the player is told when this track becomes the one playing.
    output: OutputInfo,
}

/// Plays tracks through one UPnP AV MediaRenderer.
#[derive(Debug)]
pub struct UpnpRenderer {
    device: UpnpDevice,
    server: Option<MediaServer>,
    dir: Option<WorkDir>,
    current: Option<Current>,
    /// The track handed to `SetNextAVTransportURI`, not yet playing.
    next: Option<Current>,
    /// The track that just finished; kept until the next hand-off in case the renderer is
    /// still buffering from it.
    previous: Option<Current>,
    /// The renderer refused or ignored `SetNextAVTransportURI`: every track starts afresh.
    no_set_next: bool,
    /// Send DSD64 as DoP in FLAC when the renderer lists no DSD format (opt-in).
    dop: bool,
    protocol_info: Option<Vec<ProtocolEntry>>,
    tracks: u64,
    probe: Probe,
    /// Last hardware volume/mute read or sent.
    hw_volume: Option<u8>,
    hw_mute: Option<bool>,
    /// Last engine gain snapshot received, so `Command::SetMute` does not overwrite volume.
    last_engine_db: Option<f32>,
    last_engine_mute: Option<bool>,
}

impl UpnpRenderer {
    /// Creates a renderer for `device`.
    pub fn new(device: UpnpDevice) -> UpnpRenderer {
        UpnpRenderer {
            device,
            server: None,
            dir: None,
            current: None,
            next: None,
            previous: None,
            no_set_next: false,
            dop: false,
            protocol_info: None,
            tracks: 0,
            probe: tcp_reachable,
            hw_volume: None,
            hw_mute: None,
            last_engine_db: None,
            last_engine_mute: None,
        }
    }

    /// Sends DSD64 as DoP in 24-bit FLAC when the renderer lists no DSD format. Off by default:
    /// a renderer that is not DoP-aware plays noise, and a volume below 100 % breaks DoP.
    #[must_use]
    pub fn with_dop(mut self, dop: bool) -> UpnpRenderer {
        self.dop = dop;
        self
    }

    fn call_service(&self, ep: &ServiceEndpoint, action: &str, args: &[(&str, &str)]) -> Result<String> {
        upnp::soap(&self.device.authority, &ep.control_url, &ep.service_type, action, args, TIMEOUT)
    }

    fn call_av(&self, action: &str, args: &[(&str, &str)]) -> Result<String> {
        let mut all = vec![("InstanceID", "0")];
        all.extend_from_slice(args);
        self.call_service(&self.device.av_transport, action, &all)
    }

    /// Reads the renderer's current volume (`0..=100`) from `RenderingControl`.
    pub fn get_volume(&self) -> Result<u8> {
        let Some(rc) = &self.device.rendering_control else {
            return Err(Error::Refused {
                action: "GetVolume".to_owned(),
                detail: "renderer has no RenderingControl service".to_owned(),
            });
        };
        let xml = self.call_service(rc, "GetVolume", &[("InstanceID", "0"), ("Channel", "Master")])?;
        let val = element_text(&xml, "CurrentVolume")
            .ok_or_else(|| Error::Protocol("missing CurrentVolume".to_owned()))?;
        let vol: u16 =
            val.trim().parse().map_err(|_| Error::Protocol(format!("bad CurrentVolume: {val}")))?;
        Ok(vol.min(100) as u8)
    }

    /// Sets the renderer's volume (`0..=100`) via `RenderingControl`.
    pub fn set_volume(&mut self, volume: u8) -> Result<()> {
        let Some(rc) = self.device.rendering_control.clone() else {
            return Err(Error::Refused {
                action: "SetVolume".to_owned(),
                detail: "renderer has no RenderingControl service".to_owned(),
            });
        };
        let clamped = volume.min(100);
        let vol_str = clamped.to_string();
        self.call_service(
            &rc,
            "SetVolume",
            &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredVolume", &vol_str)],
        )?;
        self.hw_volume = Some(clamped);
        Ok(())
    }

    /// Reads the renderer's mute state from `RenderingControl`.
    pub fn get_mute(&self) -> Result<bool> {
        let Some(rc) = &self.device.rendering_control else {
            return Err(Error::Refused {
                action: "GetMute".to_owned(),
                detail: "renderer has no RenderingControl service".to_owned(),
            });
        };
        let xml = self.call_service(rc, "GetMute", &[("InstanceID", "0"), ("Channel", "Master")])?;
        let val = element_text(&xml, "CurrentMute")
            .ok_or_else(|| Error::Protocol("missing CurrentMute".to_owned()))?;
        Ok(matches!(val.trim(), "1" | "true" | "TRUE"))
    }

    /// Sets the renderer's mute state via `RenderingControl`.
    pub fn set_mute(&mut self, muted: bool) -> Result<()> {
        let Some(rc) = self.device.rendering_control.clone() else {
            return Err(Error::Refused {
                action: "SetMute".to_owned(),
                detail: "renderer has no RenderingControl service".to_owned(),
            });
        };
        let val = if muted { "1" } else { "0" };
        self.call_service(
            &rc,
            "SetMute",
            &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredMute", val)],
        )?;
        self.hw_mute = Some(muted);
        Ok(())
    }

    /// Cached hardware volume from the last `GetVolume` or `SetVolume`, if known.
    pub fn last_volume(&self) -> Option<u8> {
        self.hw_volume
    }

    /// Cached hardware mute state from the last `GetMute` or `SetMute`, if known.
    pub fn last_mute(&self) -> Option<bool> {
        self.hw_mute
    }

    fn sync_hw_state(&mut self) {
        if self.device.rendering_control.is_none() {
            return;
        }
        if let Ok(v) = self.get_volume() {
            self.hw_volume = Some(v);
        }
        if let Ok(m) = self.get_mute() {
            self.hw_mute = Some(m);
        }
    }

    fn protocol_entries(&mut self) -> &[ProtocolEntry] {
        if self.protocol_info.is_none() {
            let entries = self
                .device
                .connection_manager
                .as_ref()
                .and_then(|cm| self.call_service(cm, "GetProtocolInfo", &[]).ok())
                .and_then(|xml| element_text(&xml, "Sink"))
                .map(|sink| parse_protocol_info(&sink))
                .unwrap_or_default();
            self.protocol_info = Some(entries);
        }
        self.protocol_info.as_deref().unwrap_or(&[])
    }

    fn server(&mut self) -> Result<&MediaServer> {
        if self.server.is_none() {
            self.server = Some(MediaServer::bind(upnp::local_ip_for(&self.device.authority)?)?);
        }
        self.server.as_ref().ok_or_else(|| Error::Protocol("media server".to_owned()))
    }

    fn direct_output_info(&self, info: &TrackInfo) -> OutputInfo {
        let format = match info.encoding {
            Encoding::Dsd { rate } => {
                format!("{} DSD{}, {} ch", info.container, rate / 44_100, info.channels)
            }
            Encoding::Pcm { rate } => match info.bit_depth {
                Some(bits) => format!("{} {bits}-bit {}, {} ch", info.container, khz(rate), info.channels),
                None => format!("{} {}, {} ch", info.container, khz(rate), info.channels),
            },
            _ => info.describe(),
        };
        let mut out = OutputInfo::new(format!("UPnP {}", self.device.name), format);
        out.rate = match info.encoding {
            Encoding::Dsd { rate } => Some(rate),
            Encoding::Pcm { rate } => Some(rate),
            _ => None,
        };
        if matches!(info.encoding, Encoding::Dsd { .. }) {
            out.delivery = Delivery::Dsd;
        }
        out
    }

    fn publish_direct(
        &mut self,
        info: &TrackInfo,
        matched_mime: &str,
    ) -> Result<(String, String, OutputInfo)> {
        let (ext, static_mime) = container_defaults(info.container)
            .ok_or_else(|| Error::Protocol("unsupported direct container".to_owned()))?;
        let url = self.server()?.publish(info.path.clone(), static_mime, ext);
        let protocol_info = format!("http-get:*:{matched_mime}:*");
        let meta = didl_metadata(&info.title, &url, &protocol_info, info.duration());
        Ok((url, meta, self.direct_output_info(info)))
    }

    fn publish_encoded(&mut self, source: &mut dyn Source) -> Result<(String, String, PathBuf, OutputInfo)> {
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("upnp")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, file) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let info = source.info().clone();
        let out = BufWriter::new(created);
        let encoded = encode(source, MAX_RATE, out, &AtomicBool::new(false));
        let enc = match encoded {
            Ok((enc, _)) => enc,
            Err(e) => {
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let duration = Duration::from_secs_f64(enc.frames as f64 / f64::from(enc.rate.max(1)));
        let url = self.server()?.publish(file.clone(), "audio/flac", "flac");
        let meta = didl_metadata(&info.title, &url, "http-get:*:audio/flac:*", duration);
        let mut output = OutputInfo::new(
            format!("UPnP {}", self.device.name),
            format!("FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels),
        );
        output.rate = Some(enc.rate);
        if enc.rate != info.rate {
            output.resampled_from = Some(info.rate);
        }
        Ok((url, meta, file, output))
    }

    fn publish_dop(&mut self, info: &TrackInfo) -> Result<(String, String, PathBuf, OutputInfo)> {
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("upnp")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, file) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let encoded = dop::encode_dop(&info.path, BufWriter::new(created), &AtomicBool::new(false));
        let enc = match encoded {
            Ok((enc, _)) => enc,
            Err(e) => {
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let duration = Duration::from_secs_f64(enc.frames as f64 / f64::from(enc.rate.max(1)));
        let url = self.server()?.publish(file.clone(), "audio/flac", "flac");
        let meta = didl_metadata(&info.title, &url, "http-get:*:audio/flac:*", duration);
        let mut output = OutputInfo::new(
            format!("UPnP {}", self.device.name),
            format!("DSD64 as DoP in FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels),
        );
        output.rate = Some(enc.rate);
        output.delivery = Delivery::Dsd;
        Ok((url, meta, file, output))
    }

    /// Publishes `source` for the renderer: the original file, DoP or 24-bit FLAC.
    fn prepare(&mut self, mut source: Box<dyn Source>) -> Result<(Current, String)> {
        let info = source.info().clone();
        let matched = match_container_mime(self.protocol_entries(), info.container);
        let (url, meta, owned_file, output) = match matched {
            Some(ref mime) if info.path.is_file() => {
                let (url, meta, out) = self.publish_direct(&info, mime)?;
                (url, meta, None, out)
            }
            _ if self.dop && matches!(info.encoding, Encoding::Dsd { .. }) && dop::eligible(&info.path) => {
                let (url, meta, file, out) = self.publish_dop(&info)?;
                (url, meta, Some(file), out)
            }
            _ => {
                let (url, meta, file, out) = self.publish_encoded(source.as_mut())?;
                (url, meta, Some(file), out)
            }
        };
        let current = Current {
            url,
            owned_file,
            started: Instant::now(),
            seen_playing: false,
            paused: false,
            position: Duration::ZERO,
            polled: Instant::now(),
            output,
        };
        Ok((current, meta))
    }

    fn begin(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        (self.probe)(&self.device.authority, TIMEOUT)?;
        if self.hw_volume.is_none() {
            self.sync_hw_state();
        }
        let (current, meta) = self.prepare(source)?;
        let output = current.output.clone();
        let played = self
            .call_av("SetAVTransportURI", &[("CurrentURI", &current.url), ("CurrentURIMetaData", &meta)])
            .and_then(|_| self.call_av("Play", &[("Speed", "1")]));
        self.current = Some(current);
        played?;
        Ok(output)
    }

    fn discard(&self, c: Current) {
        if let Some(s) = &self.server {
            s.withdraw(&c.url);
        }
        if let Some(file) = c.owned_file {
            let _ = std::fs::remove_file(&file);
        }
    }

    fn release(&mut self) {
        for c in [self.current.take(), self.next.take(), self.previous.take()].into_iter().flatten() {
            self.discard(c);
        }
    }
}

impl Drop for UpnpRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Renderer for UpnpRenderer {
    fn name(&self) -> String {
        format!("UPnP {}", self.device.name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn set_gain(&mut self, gain: Gain, snap: bool) {
        if snap {
            // Track start: keep the renderer's own volume and record the engine baseline.
            self.last_engine_db = Some(gain.volume_db);
            self.last_engine_mute = Some(gain.muted);
            return;
        }
        if self.device.rendering_control.is_none() {
            return;
        }
        if self.last_engine_mute != Some(gain.muted) {
            self.last_engine_mute = Some(gain.muted);
            let _ = self.set_mute(gain.muted);
        }
        if self.last_engine_db != Some(gain.volume_db) {
            self.last_engine_db = Some(gain.volume_db);
            let _ = self.set_volume(db_to_percent(gain.volume_db));
        }
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        self.stop();
        self.begin(source).map_err(|e| {
            self.release();
            e.into()
        })
    }

    fn start_gapless(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
    ) -> dsdamp_engine::Result<(OutputInfo, bool)> {
        let out = self.start(source)?;
        let queued = match next {
            Some(n) => self.queue_next(n).unwrap_or(false),
            None => false,
        };
        Ok((out, queued))
    }

    fn queue_next(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<bool> {
        if self.no_set_next || self.next.is_some() || self.current.is_none() {
            return Ok(false);
        }
        let (next, meta) = self.prepare(source)?;
        let set =
            self.call_av("SetNextAVTransportURI", &[("NextURI", &next.url), ("NextURIMetaData", &meta)]);
        if set.is_err() {
            self.no_set_next = true;
            self.discard(next);
            return Ok(false);
        }
        self.next = Some(next);
        Ok(true)
    }

    fn drop_pending(&mut self) {
        if let Some(n) = self.next.take() {
            if self.current.is_some() {
                let _ = self.call_av("SetNextAVTransportURI", &[("NextURI", ""), ("NextURIMetaData", "")]);
            }
            self.discard(n);
        }
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        if self.current.is_none() {
            return Ok(());
        }
        if paused {
            self.call_av("Pause", &[])?;
        } else {
            self.call_av("Play", &[("Speed", "1")])?;
        }
        if let Some(c) = &mut self.current {
            c.paused = paused;
            c.polled = Instant::now();
        }
        Ok(())
    }

    fn stop(&mut self) {
        if self.current.is_some() {
            let _ = self.call_av("Stop", &[]);
        }
        self.release();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        let Some(c) = &self.current else { return Ok(Progress::default()) };
        if c.polled.elapsed() < POLL_EVERY {
            let extra = if c.paused || !c.seen_playing { Duration::ZERO } else { c.polled.elapsed() };
            return Ok(Progress::new(c.position + extra, false));
        }
        let info = self.call_av("GetTransportInfo", &[])?;
        let state = element_text(&info, "CurrentTransportState").unwrap_or_default();
        let pos = self.call_av("GetPositionInfo", &[])?;
        let uri = element_text(&pos, "TrackURI").unwrap_or_default();
        let rel = element_text(&pos, "RelTime").as_deref().and_then(parse_clock);
        let next_url = self.next.as_ref().map(|n| n.url.clone());
        let Some(c) = &mut self.current else { return Ok(Progress::default()) };
        c.polled = Instant::now();
        if let Some(p) = rel {
            c.position = p;
        }
        let on_current = same_resource(&uri, &c.url);
        if state == "PLAYING" && on_current {
            c.seen_playing = true;
        }
        if c.seen_playing && next_url.as_deref().is_some_and(|n| same_resource(&uri, n)) {
            return Ok(self.cross_to_next(rel));
        }
        let taken_over = c.seen_playing && !uri.is_empty() && !on_current;
        let ended = c.seen_playing && matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT");
        if !c.seen_playing && c.started.elapsed() > START_GRACE {
            return Err(Error::Protocol(format!("the renderer did not start playing (state {state})")).into());
        }
        let position = c.position;
        if ended && self.next.is_some() {
            // It stopped with a track queued: it ignored the hand-off.
            self.no_set_next = true;
            if let Some(n) = self.next.take() {
                self.discard(n);
            }
        }
        Ok(Progress::new(position, ended || taken_over))
    }
}

impl UpnpRenderer {
    /// The renderer is now playing the queued track.
    fn cross_to_next(&mut self, rel: Option<Duration>) -> Progress {
        let Some(mut now) = self.next.take() else { return Progress::default() };
        now.seen_playing = true;
        now.started = Instant::now();
        now.polled = Instant::now();
        now.position = rel.unwrap_or(Duration::ZERO);
        let output = now.output.clone();
        let position = now.position;
        if let Some(old) = self.previous.take() {
            self.discard(old);
        }
        self.previous = self.current.replace(now);
        let mut progress = Progress::new(position, false);
        progress.advanced = true;
        progress.output = Some(output);
        progress
    }
}

/// Whether two URLs name the same served file: renderers rewrite the host or the scheme text.
fn same_resource(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (http::parse_url(a), http::parse_url(b)) {
        (Some(x), Some(y)) => !x.path.is_empty() && x.path == y.path,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DESC: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
    <friendlyName>Living Room DAC</friendlyName>
    <modelName>Network Player</modelName>
    <UDN>uuid:12345678-abcd-ef01-2345-6789abcdef01</UDN>
    <serviceList>
      <service>
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <controlURL>/upnp/control/avtransport1</controlURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
        <controlURL>/upnp/control/renderingcontrol1</controlURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType>
        <controlURL>/upnp/control/connectionmanager1</controlURL>
      </service>
    </serviceList>
  </device>
</root>"#;

    #[test]
    fn parses_media_renderer_description() {
        let d = parse_description(SAMPLE_DESC, "10.0.0.5:49152").unwrap();
        assert_eq!(d.name, "Living Room DAC");
        assert_eq!(d.model, "Network Player");
        assert_eq!(d.uuid, "12345678-abcd-ef01-2345-6789abcdef01");
        assert_eq!(d.av_transport.control_url, "/upnp/control/avtransport1");
        assert_eq!(d.rendering_control.as_ref().unwrap().control_url, "/upnp/control/renderingcontrol1");
        assert_eq!(d.connection_manager.as_ref().unwrap().control_url, "/upnp/control/connectionmanager1");
    }

    #[test]
    fn rejects_description_without_av_transport_or_foreign_control_url() {
        let openhome_only = "<root><device><friendlyName>OH</friendlyName><UDN>uuid:oh</UDN>\
            <serviceList><service><serviceType>urn:av-openhome-org:service:Playlist:1</serviceType>\
            <controlURL>/oh/playlist</controlURL></service></serviceList></device></root>";
        assert!(parse_description(openhome_only, "10.0.0.5:49152").is_none());

        let foreign = "<root><device><friendlyName>Bad</friendlyName><UDN>uuid:bad</UDN>\
            <serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>\
            <controlURL>http://10.0.0.9:80/ctrl</controlURL></service></serviceList></device></root>";
        assert!(parse_description(foreign, "10.0.0.5:49152").is_none());
    }

    #[test]
    fn resolves_relative_and_same_host_control_urls() {
        assert_eq!(resolve_control_url("/ctrl", "10.0.0.5:80", "/base").as_deref(), Some("/ctrl"));
        assert_eq!(resolve_control_url("av/ctrl", "10.0.0.5:80", "/upnp").as_deref(), Some("/upnp/av/ctrl"));
        assert_eq!(
            resolve_control_url("http://10.0.0.5:80/av/ctrl", "10.0.0.5:80", "").as_deref(),
            Some("/av/ctrl")
        );
        assert_eq!(resolve_control_url("http://10.0.0.9:80/av", "10.0.0.5:80", ""), None);
        assert_eq!(resolve_control_url("https://10.0.0.5:80/av", "10.0.0.5:80", ""), None);
        assert_eq!(resolve_control_url("/a\r\nX: y", "10.0.0.5:80", ""), None);
    }

    #[test]
    fn parses_protocol_info_and_matches_aliases() {
        let sink = "http-get:*:audio/x-flac:DLNA.ORG_OP=01,http-get:*:audio/x-dsf:*,http-get:*:audio/wav:*,internal:*:audio/flac:*";
        let entries = parse_protocol_info(sink);
        assert_eq!(entries.len(), 3);
        assert_eq!(match_container_mime(&entries, Container::Flac).as_deref(), Some("audio/x-flac"));
        assert_eq!(match_container_mime(&entries, Container::Dsf).as_deref(), Some("audio/x-dsf"));
        assert_eq!(match_container_mime(&entries, Container::Wav).as_deref(), Some("audio/wav"));
        assert_eq!(match_container_mime(&entries, Container::Dff), None);

        // Empty sink falls back to direct FLAC/WAV and transcodes DSD.
        assert_eq!(match_container_mime(&[], Container::Flac).as_deref(), Some("audio/flac"));
        assert_eq!(match_container_mime(&[], Container::Wav).as_deref(), Some("audio/wav"));
        assert_eq!(match_container_mime(&[], Container::Dsf), None);
    }

    #[test]
    fn maps_db_volume_linearly_to_percent() {
        assert_eq!(db_to_percent(VOLUME_MIN_DB), 0);
        assert_eq!(db_to_percent(VOLUME_MAX_DB), 100);
        assert_eq!(db_to_percent(-40.0), 50);
        assert_eq!(db_to_percent(-200.0), 0);
        assert_eq!(db_to_percent(10.0), 100);
        assert_eq!(db_to_percent(f32::NAN), 100);
    }

    #[test]
    fn find_among_matches_case_insensitively() {
        let d1 = parse_description(SAMPLE_DESC, "10.0.0.5:49152").unwrap();
        let mut d2 = d1.clone();
        d2.name = "Bedroom".to_owned();
        d2.uuid = "other".to_owned();
        assert_eq!(find_among(std::slice::from_ref(&d1), None).unwrap().name, "Living Room DAC");
        assert!(find_among(&[d1.clone(), d2.clone()], None).is_err());
        assert_eq!(find_among(&[d1, d2], Some("bedroom")).unwrap().name, "Bedroom");
        assert!(find_among(&[], None).is_err());
    }
}
