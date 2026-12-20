//! Sonos speakers: found with SSDP, controlled through UPnP AVTransport, and fed a 24-bit
//! FLAC file (44.1 or 48 kHz) that they pull from [`crate::http::MediaServer`].
//!
//! The player opens a TCP connection to the control port before converting the track. If
//! that connection fails or times out, the queue stops. Otherwise the track is converted to a
//! temporary FLAC file on a worker thread, and the speaker is told to play once the first
//! [`HEAD_START`] of audio is written; it streams the rest as it is written
//! ([`crate::stream`]). Volume is the speaker's own.

use crate::error::{Error, Result};
use crate::http::{self, MediaServer};
use crate::stream::Encoding;
use crate::upnp::{self, attribute, element_text, escape, tags};
use crate::workdir::WorkDir;
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::source::{Source, khz};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What Sonos plays: FLAC up to 48 kHz.
pub const MAX_RATE: u32 = 48_000;
const AV_TRANSPORT: &str = "urn:schemas-upnp-org:service:AVTransport:1";
const AV_CONTROL: &str = "/MediaRenderer/AVTransport/Control";
const ZONE_TOPOLOGY: &str = "urn:schemas-upnp-org:service:ZoneGroupTopology:1";
const ZONE_CONTROL: &str = "/ZoneGroupTopology/Control";
const SEARCH_TARGET: &str = "urn:schemas-upnp-org:device:ZonePlayer:1";
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long fetching the descriptions of the speakers that answered may take, in all.
const FETCH_DEADLINE: Duration = Duration::from_secs(10);
/// Descriptions fetched at once.
const FETCH_WORKERS: usize = 8;
/// How often the speaker is asked how far it has got.
const POLL_EVERY: Duration = Duration::from_secs(1);
/// Audio encoded before the speaker is told to play; the rest is encoded as it streams.
pub const HEAD_START: Duration = Duration::from_secs(2);
/// How long a speaker may take to start a track.
const START_GRACE: Duration = Duration::from_secs(30);

/// A Sonos speaker on the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SonosDevice {
    /// The room name, as the Sonos app shows it.
    pub name: String,
    /// The model, for example `Sonos One`.
    pub model: String,
    /// `host:port` of its UPnP services.
    pub authority: String,
    /// Its unique id (`RINCON_...`).
    pub uuid: String,
}

/// Reads a device description: the room name (or friendly name), model and UUID.
pub fn parse_description(xml: &str, authority: &str) -> Option<SonosDevice> {
    let name = element_text(xml, "roomName").or_else(|| element_text(xml, "friendlyName"))?;
    let uuid = element_text(xml, "UDN")?;
    Some(SonosDevice {
        name: name.trim().to_owned(),
        model: element_text(xml, "modelName").unwrap_or_default().trim().to_owned(),
        authority: authority.to_owned(),
        uuid: uuid.trim().trim_start_matches("uuid:").to_owned(),
    })
}

/// Finds the Sonos speakers that answer within `wait`, sorted by room name. Bridges and
/// Boosts (which play nothing) are left out. Only a description URL that names the address
/// the reply came from, on the local network, is fetched; the fetches run in parallel and the
/// whole discovery ends 10 s after the search.
pub fn discover(wait: Duration) -> Result<Vec<SonosDevice>> {
    let urls: Vec<http::HttpUrl> =
        upnp::search(SEARCH_TARGET, wait)?.iter().filter_map(upnp::SsdpReply::trusted_location).collect();
    let mut found: Vec<SonosDevice> = Vec::new();
    for d in fetch_descriptions(&urls, Instant::now() + FETCH_DEADLINE, FETCH_WORKERS) {
        let silent = ["Bridge", "Boost"].iter().any(|m| d.model.contains(m));
        if !silent && !found.iter().any(|f| f.uuid == d.uuid) {
            found.push(d);
        }
    }
    found.sort_by_key(|a| a.name.to_lowercase());
    Ok(found)
}

/// Fetches and reads the descriptions at `urls`, `workers` at a time, starting no fetch after
/// `deadline` and ending every fetch by it. Devices come back in the order of `urls`.
fn fetch_descriptions(urls: &[http::HttpUrl], deadline: Instant, workers: usize) -> Vec<SonosDevice> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, SonosDevice)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(urls.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(i) else { return };
                    let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
                    else {
                        return;
                    };
                    let Ok(r) = http::request(&url.authority, "GET", &url.path, &[], b"", TIMEOUT.min(left))
                    else {
                        continue;
                    };
                    if let Some(d) = parse_description(&String::from_utf8_lossy(&r.body), &url.authority) {
                        done.lock().unwrap_or_else(PoisonError::into_inner).push((i, d));
                    }
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, d)| d).collect()
}

/// The speaker named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find(name: Option<&str>, wait: Duration) -> Result<SonosDevice> {
    find_among(&discover(wait)?, name)
}

/// The speaker in `all` named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find_among(all: &[SonosDevice], name: Option<&str>) -> Result<SonosDevice> {
    let names = || all.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => all
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(n))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("{n:?} (found: {})", names()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no Sonos speaker answered".to_owned())),
        None => Err(Error::NotFound(format!("several speakers, name one with --device: {}", names()))),
    }
}

/// In a `GetZoneGroupState` reply, the `host:port` of the coordinator of the group that
/// `uuid` belongs to, if that coordinator is one of the `known` speakers (same UUID, same
/// address). Any other coordinator is ignored: a speaker's reply must not send our commands
/// to a host that discovery did not find.
pub fn coordinator_in(zone_state: &str, uuid: &str, known: &[SonosDevice]) -> Option<String> {
    let groups = tags(zone_state, "ZoneGroup");
    for (i, &(tag, after)) in groups.iter().enumerate() {
        // A group runs to the start of the next one, so every byte is scanned once.
        let end = groups.get(i + 1).map_or(zone_state.len(), |&(_, next)| next);
        let Some(coord) = attribute(tag, "Coordinator") else { continue };
        let members = tags(&zone_state[after..end], "ZoneGroupMember");
        if !members.iter().any(|(m, _)| attribute(m, "UUID").as_deref() == Some(uuid)) {
            continue;
        }
        let location = members
            .iter()
            .find(|(m, _)| attribute(m, "UUID").as_deref() == Some(coord.as_str()))
            .and_then(|(m, _)| attribute(m, "Location"))?;
        // Like a reply's own URL, the coordinator's must be on the local network.
        let authority = http::lan_url(&location)?.authority;
        return known.iter().any(|k| k.uuid == coord && k.authority == authority).then_some(authority);
    }
    None
}

/// Where AVTransport commands for `d` go: the coordinator of its group (a grouped speaker
/// refuses them itself) when it is `d` or one of the discovered `speakers`, otherwise `d`.
fn transport_authority(d: &SonosDevice, speakers: &[SonosDevice]) -> String {
    let known: Vec<SonosDevice> = std::iter::once(d).chain(speakers).cloned().collect();
    upnp::soap(&d.authority, ZONE_CONTROL, ZONE_TOPOLOGY, "GetZoneGroupState", &[], TIMEOUT)
        .ok()
        .and_then(|xml| element_text(&xml, "ZoneGroupState"))
        .and_then(|state| coordinator_in(&state, &d.uuid, &known))
        .unwrap_or_else(|| d.authority.clone())
}

/// Opens a TCP connection to the control port and drops it. A refusal or a timeout means
/// the speaker cannot be reached.
fn tcp_reachable(authority: &str, timeout: Duration) -> Result<()> {
    let addr = std::net::ToSocketAddrs::to_socket_addrs(authority)
        .map_err(crate::error::unreachable_io)?
        .next()
        .ok_or_else(|| Error::OutputUnavailable(format!("no address for {authority}")))?;
    TcpStream::connect_timeout(&addr, timeout).map_err(crate::error::unreachable_io)?;
    Ok(())
}

/// How [`SonosRenderer`] checks the control port. Tests replace it so they do not wait on
/// the operating system's connect timer.
type Probe = fn(&str, Duration) -> Result<()>;

/// The local address that reaches `authority`.
pub(crate) fn local_ip_for(authority: &str) -> Result<IpAddr> {
    let addr: SocketAddr = std::net::ToSocketAddrs::to_socket_addrs(authority)?
        .next()
        .ok_or_else(|| Error::NotFound(authority.to_owned()))?;
    let sock = UdpSocket::bind(SocketAddr::new(
        if addr.is_ipv4() { IpAddr::from([0, 0, 0, 0]) } else { IpAddr::from([0u16; 8]) },
        0,
    ))?;
    sock.connect(addr)?;
    Ok(sock.local_addr()?.ip())
}

/// `H:MM:SS` (or `H:MM:SS.fff`) to a duration.
pub fn parse_clock(s: &str) -> Option<Duration> {
    let mut parts = s.trim().split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let secs: f64 = sec.parse().ok()?;
    let (h, m) = (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?);
    if h > 1_000_000 || m >= 60 || !(secs.is_finite() && (0.0..60.0).contains(&secs)) {
        return None;
    }
    Some(Duration::from_secs(h * 3600 + m * 60) + Duration::from_secs_f64(secs))
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The DIDL-Lite metadata Sonos shows for a track.
fn didl(title: &str, url: &str, duration: Duration) -> String {
    format!(
        "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\"><item id=\"dsdamp\" parentID=\"0\" restricted=\"1\">\
         <dc:title>{}</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:audio/flac:*\" duration=\"{}\">{}</res></item></DIDL-Lite>",
        escape(title),
        clock(duration),
        escape(url)
    )
}

#[derive(Debug)]
struct Current {
    url: String,
    file: PathBuf,
    /// The encode, until the track is released.
    encoding: Option<Encoding>,
    started: Instant,
    seen_playing: bool,
    paused: bool,
    position: Duration,
    polled: Instant,
}

/// Plays through one Sonos speaker (or its group).
#[derive(Debug)]
pub struct SonosRenderer {
    device: SonosDevice,
    /// Where AVTransport commands go.
    transport: String,
    server: Option<MediaServer>,
    dir: Option<WorkDir>,
    current: Option<Current>,
    tracks: u64,
    probe: Probe,
}

impl SonosRenderer {
    /// A renderer for `device`. A grouped speaker plays through its group only when the
    /// group's coordinator is `device` itself; use [`SonosRenderer::with_speakers`] with the
    /// discovered speakers to allow the others.
    pub fn new(device: SonosDevice) -> SonosRenderer {
        SonosRenderer::with_speakers(device, &[])
    }

    /// A renderer for `device` that sends its commands to the coordinator of the speaker's
    /// group when that coordinator is one of `speakers` (from [`discover`]), and to `device`
    /// otherwise.
    pub fn with_speakers(device: SonosDevice, speakers: &[SonosDevice]) -> SonosRenderer {
        let transport = transport_authority(&device, speakers);
        SonosRenderer {
            device,
            transport,
            server: None,
            dir: None,
            current: None,
            tracks: 0,
            probe: tcp_reachable,
        }
    }

    fn call(&self, action: &str, args: &[(&str, &str)]) -> Result<String> {
        let mut all = vec![("InstanceID", "0")];
        all.extend_from_slice(args);
        upnp::soap(&self.transport, AV_CONTROL, AV_TRANSPORT, action, &all, TIMEOUT)
    }

    fn server(&mut self) -> Result<&MediaServer> {
        if self.server.is_none() {
            self.server = Some(MediaServer::bind(local_ip_for(&self.transport)?)?);
        }
        self.server.as_ref().ok_or_else(|| Error::Protocol("media server".to_owned()))
    }

    fn begin(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        (self.probe)(&self.transport, TIMEOUT)?;
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("sonos")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, file) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let title = source.info().title.clone();
        let encoding = match Encoding::start(source, MAX_RATE, created).and_then(|e| {
            e.wait_head(HEAD_START)?;
            Ok(e)
        }) {
            Ok(e) => e,
            Err(e) => {
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let enc = encoding.format;
        let duration = Duration::from_secs_f64(enc.frames as f64 / f64::from(enc.rate.max(1)));
        let url = match self.server() {
            Ok(s) => s.publish_growing(file.clone(), "audio/flac", "flac", Some(encoding.growth())),
            Err(e) => {
                drop(encoding);
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let meta = didl(&title, &url, duration);
        let current = Current {
            url,
            file,
            encoding: Some(encoding),
            started: Instant::now(),
            seen_playing: false,
            paused: false,
            position: Duration::ZERO,
            polled: Instant::now(),
        };
        let played = self
            .call("SetAVTransportURI", &[("CurrentURI", &current.url), ("CurrentURIMetaData", &meta)])
            .and_then(|_| self.call("Play", &[("Speed", "1")]));
        self.current = Some(current);
        played?;
        Ok(OutputInfo::new(
            format!("Sonos {}", self.device.name),
            format!("FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels),
        ))
    }

    fn release(&mut self) {
        if let Some(mut c) = self.current.take() {
            if let Some(s) = &self.server {
                s.withdraw(&c.url);
            }
            // Cancels the encode and ends any stream of the file still open.
            drop(c.encoding.take());
            let _ = std::fs::remove_file(&c.file);
        }
    }
}

impl Drop for SonosRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Renderer for SonosRenderer {
    fn name(&self) -> String {
        format!("Sonos {}", self.device.name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        self.stop();
        self.begin(source).map_err(|e| {
            self.release();
            e.into()
        })
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        if self.current.is_none() {
            return Ok(());
        }
        if paused {
            self.call("Pause", &[])?;
        } else {
            self.call("Play", &[("Speed", "1")])?;
        }
        if let Some(c) = &mut self.current {
            c.paused = paused;
            c.polled = Instant::now();
        }
        Ok(())
    }

    fn stop(&mut self) {
        if self.current.is_some() {
            // The speaker may be gone or already stopped; nothing more to do either way.
            let _ = self.call("Stop", &[]);
        }
        self.release();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        let Some(c) = &self.current else { return Ok(Progress::default()) };
        if let Some(e) = &c.encoding {
            e.check()?;
        }
        if c.polled.elapsed() < POLL_EVERY {
            let extra = if c.paused || !c.seen_playing { Duration::ZERO } else { c.polled.elapsed() };
            return Ok(Progress::new(c.position + extra, false));
        }
        let info = self.call("GetTransportInfo", &[])?;
        let state = element_text(&info, "CurrentTransportState").unwrap_or_default();
        let pos = self.call("GetPositionInfo", &[])?;
        let uri = element_text(&pos, "TrackURI").unwrap_or_default();
        let rel = element_text(&pos, "RelTime").as_deref().and_then(parse_clock);
        let Some(c) = &mut self.current else { return Ok(Progress::default()) };
        c.polled = Instant::now();
        if let Some(p) = rel {
            c.position = p;
        }
        if state == "PLAYING" && uri == c.url {
            c.seen_playing = true;
        }
        let taken_over = c.seen_playing && !uri.is_empty() && uri != c.url;
        let ended = c.seen_playing && state == "STOPPED";
        if !c.seen_playing && c.started.elapsed() > START_GRACE {
            return Err(Error::Protocol(format!("the speaker did not start playing (state {state})")).into());
        }
        Ok(Progress::new(c.position, ended || taken_over))
    }
}

#[cfg(test)]
mod tests {
    use super::{Probe, *};
    use crate::encode::target_rate;

    #[test]
    fn descriptions() {
        let xml = "<root><device><friendlyName>10.0.0.2 - Sonos One</friendlyName><modelName>Sonos One</modelName>\
                   <UDN>uuid:RINCON_ABC01400</UDN><roomName>Kitchen</roomName></device></root>";
        let d = parse_description(xml, "10.0.0.2:1400").unwrap();
        assert_eq!(
            (d.name.as_str(), d.model.as_str(), d.uuid.as_str()),
            ("Kitchen", "Sonos One", "RINCON_ABC01400")
        );
    }

    /// A discovered speaker.
    fn known(uuid: &str, authority: &str) -> SonosDevice {
        SonosDevice {
            name: uuid.to_owned(),
            model: "Sonos One".to_owned(),
            authority: authority.to_owned(),
            uuid: uuid.to_owned(),
        }
    }

    #[test]
    fn group_coordinators() {
        let state = "<ZoneGroupState><ZoneGroups>\
            <ZoneGroup Coordinator=\"RINCON_A\" ID=\"g1\"><ZoneGroupMember UUID=\"RINCON_A\" Location=\"http://10.0.0.5:1400/xml/device_description.xml\" ZoneName=\"Den\"/>\
            <ZoneGroupMember UUID=\"RINCON_B\" Location=\"http://10.0.0.6:1400/xml/device_description.xml\" ZoneName=\"Hall\"/></ZoneGroup>\
            <ZoneGroup Coordinator=\"RINCON_C\" ID=\"g2\"><ZoneGroupMember UUID=\"RINCON_C\" Location=\"http://10.0.0.7:1400/x.xml\"/></ZoneGroup>\
            </ZoneGroups></ZoneGroupState>";
        let all = [known("RINCON_A", "10.0.0.5:1400"), known("RINCON_C", "10.0.0.7:1400")];
        assert_eq!(coordinator_in(state, "RINCON_B", &all).as_deref(), Some("10.0.0.5:1400"));
        assert_eq!(coordinator_in(state, "RINCON_C", &all).as_deref(), Some("10.0.0.7:1400"));
        assert_eq!(coordinator_in(state, "RINCON_Z", &all), None);
    }

    #[test]
    fn only_a_discovered_speaker_is_accepted_as_coordinator() {
        // RINCON_B says its coordinator is RINCON_X at another LAN address.
        let state = "<ZoneGroup Coordinator=\"RINCON_X\"><ZoneGroupMember UUID=\"RINCON_X\" Location=\"http://10.0.0.9:80/x\"/>\
                     <ZoneGroupMember UUID=\"RINCON_B\" Location=\"http://10.0.0.6:1400/x\"/></ZoneGroup>";
        // Not discovered at all.
        assert_eq!(coordinator_in(state, "RINCON_B", &[known("RINCON_B", "10.0.0.6:1400")]), None);
        // Discovered, but the reply names another address for it.
        assert_eq!(coordinator_in(state, "RINCON_B", &[known("RINCON_X", "10.0.0.9:1400")]), None);
        // Another speaker at that address.
        assert_eq!(coordinator_in(state, "RINCON_B", &[known("RINCON_Y", "10.0.0.9:80")]), None);
        // Discovered with the same UUID and address.
        assert_eq!(
            coordinator_in(state, "RINCON_B", &[known("RINCON_X", "10.0.0.9:80")]).as_deref(),
            Some("10.0.0.9:80")
        );
    }

    #[test]
    fn group_coordinators_are_found_in_linear_time() {
        let state = "<ZoneGroup Coordinator=\"a\">".repeat(1_000_000 / 26);
        let t = Instant::now();
        assert_eq!(coordinator_in(&state, "RINCON_X", &[known("a", "10.0.0.5:1400")]), None);
        let limit = if cfg!(debug_assertions) { Duration::from_secs(2) } else { Duration::from_millis(100) };
        assert!(t.elapsed() < limit, "took {:?}", t.elapsed());
    }

    #[test]
    fn a_coordinator_location_must_be_on_the_lan() {
        let state = |loc: &str| {
            format!(
                "<ZoneGroup Coordinator=\"RINCON_A\"><ZoneGroupMember UUID=\"RINCON_A\" Location=\"{loc}\"/>\
                 <ZoneGroupMember UUID=\"RINCON_B\" Location=\"http://10.0.0.6:1400/x\"/></ZoneGroup>"
            )
        };
        let all = [known("RINCON_A", "10.0.0.5:1400")];
        assert!(coordinator_in(&state("http://10.0.0.5:1400/x"), "RINCON_B", &all).is_some());
        for bad in [
            "http://8.8.8.8:1400/x",
            "http://127.0.0.1:631/x",
            "http://speaker:1400/x",
            "http://10.0.0.5:1400/a b",
            "http://10.0.0.5:1400/a&#10;GET /",
        ] {
            let all = [known("RINCON_A", "10.0.0.5:1400"), known("RINCON_A", "127.0.0.1:631")];
            assert_eq!(coordinator_in(&state(bad), "RINCON_B", &all), None, "{bad}");
        }
    }

    #[test]
    fn descriptions_are_fetched_in_parallel_under_one_deadline() {
        // Twenty servers that accept and never answer: one after another they would take
        // twenty timeouts; in parallel under a deadline the whole fetch ends with it.
        let listeners: Vec<_> =
            (0..20).map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap()).collect();
        let urls: Vec<http::HttpUrl> = listeners
            .iter()
            .map(|l| http::HttpUrl {
                authority: l.local_addr().unwrap().to_string(),
                path: "/d.xml".to_owned(),
            })
            .collect();
        let t = Instant::now();
        let found = fetch_descriptions(&urls, Instant::now() + Duration::from_millis(400), 8);
        assert!(found.is_empty());
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    #[test]
    fn descriptions_from_several_speakers_are_all_read() {
        let servers: Vec<_> = (0..6)
            .map(|n| {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let addr = listener.local_addr().unwrap();
                std::thread::spawn(move || {
                    let (mut c, _) = listener.accept().unwrap();
                    let mut buf = [0u8; 1024];
                    let _ = std::io::Read::read(&mut c, &mut buf);
                    let xml = format!(
                        "<root><device><roomName>R{n}</roomName><UDN>uuid:RINCON_{n}</UDN></device></root>"
                    );
                    let _ = std::io::Write::write_all(
                        &mut c,
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{xml}", xml.len()).as_bytes(),
                    );
                });
                http::HttpUrl { authority: addr.to_string(), path: "/d.xml".to_owned() }
            })
            .collect();
        let found = fetch_descriptions(&servers, Instant::now() + Duration::from_secs(10), 3);
        let names: Vec<&str> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["R0", "R1", "R2", "R3", "R4", "R5"]);
    }

    #[test]
    fn clocks() {
        assert_eq!(parse_clock("0:01:05"), Some(Duration::from_secs(65)));
        assert_eq!(parse_clock("1:00:00.500"), Some(Duration::from_millis(3_600_500)));
        assert_eq!(parse_clock("NOT_IMPLEMENTED"), None);
        assert_eq!(parse_clock("0:00:61"), None);
        assert_eq!(parse_clock("0:99999999999999999999:00"), None);
        assert_eq!(parse_clock("0:18446744073709551615:00"), None);
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn metadata_is_escaped() {
        let m = didl("A & <B>", "http://h/m/x.flac?a=1&b=2", Duration::from_secs(61));
        assert!(m.contains("<dc:title>A &amp; &lt;B&gt;</dc:title>"));
        assert!(m.contains("duration=\"0:01:01\""));
        assert!(m.contains("a=1&amp;b=2"));
    }

    #[test]
    fn rate_for_dsd() {
        assert_eq!(target_rate(88_200, MAX_RATE), 44_100);
    }

    /// One silent stereo frame, enough for the encoder when the speaker can be reached.
    fn tiny_wav(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-sonos-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.wav");
        let data = [0u8; 4];
        let data_len = data.len() as u32;
        let mut body = Vec::new();
        body.extend(b"RIFF");
        body.extend((36 + data_len).to_le_bytes());
        body.extend(b"WAVEfmt ");
        body.extend(16u32.to_le_bytes());
        body.extend(1u16.to_le_bytes());
        body.extend(2u16.to_le_bytes());
        body.extend(44_100u32.to_le_bytes());
        body.extend((44_100u32 * 4).to_le_bytes());
        body.extend(4u16.to_le_bytes());
        body.extend(16u16.to_le_bytes());
        body.extend(b"data");
        body.extend(data_len.to_le_bytes());
        body.extend(data);
        std::fs::write(&path, body).unwrap();
        (dir, path)
    }

    fn renderer(authority: &str, probe: Probe) -> SonosRenderer {
        SonosRenderer {
            device: known("RINCON_TEST", authority),
            transport: authority.to_owned(),
            server: None,
            dir: None,
            current: None,
            tracks: 0,
            probe,
        }
    }

    fn down(_authority: &str, _timeout: Duration) -> Result<()> {
        Err(Error::OutputUnavailable("connection refused".to_owned()))
    }

    fn timed_out(_authority: &str, _timeout: Duration) -> Result<()> {
        Err(Error::OutputUnavailable("timed out".to_owned()))
    }

    fn reachable(_authority: &str, _timeout: Duration) -> Result<()> {
        Ok(())
    }

    #[test]
    fn an_open_control_port_is_reachable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = listener.accept();
        });
        assert!(super::tcp_reachable(&addr.to_string(), Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn a_speaker_that_cannot_be_reached_is_not_encoded() {
        let (dir, path) = tiny_wav("down");
        for probe in [down, timed_out] {
            let src = dsdamp_engine::source::open(&path).unwrap();
            let mut speaker = renderer("127.0.0.1:9", probe);
            let err = speaker.start(src).unwrap_err();
            assert!(err.is_output_level(), "{err}");
            assert_eq!(speaker.tracks, 0, "the track was encoded");
            assert!(speaker.dir.is_none());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_speaker_that_answers_and_refuses_stays_a_track_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut buf = Vec::new();
            let mut b = [0u8; 1024];
            loop {
                match std::io::Read::read(&mut conn, &mut b) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&b[..n]);
                        // Read the whole request, body included: closing with unread bytes
                        // makes the socket send a reset, which Windows reports to the
                        // client as an aborted connection instead of this reply.
                        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap_or(0));
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let xml =
                "<UPnPError><errorCode>701</errorCode><errorDescription>no</errorDescription></UPnPError>";
            let resp = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            );
            let _ = std::io::Write::write_all(&mut conn, resp.as_bytes());
        });
        let (dir, path) = tiny_wav("refuse");
        let src = dsdamp_engine::source::open(&path).unwrap();
        let mut speaker = renderer(&addr, reachable);
        let err = speaker.start(src).unwrap_err();
        assert!(!err.is_output_level(), "{err}");
        assert!(err.to_string().contains("refused"), "{err}");
        assert!(speaker.tracks > 0, "the reachable speaker was not encoded");
        let _ = std::fs::remove_dir_all(dir);
    }
}
