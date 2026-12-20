//! `RoonRenderer`: streams tracks to a Roon zone via `com.roonlabs.audioinput:1`.
//!
//! Serves each track as a growing 24-bit FLAC stream over [`crate::http::MediaServer`]. Roon
//! Core handles the zone's own DSP and RAAT transport. One `audioinput:1` session is kept alive
//! across consecutive tracks and closed on [`Renderer::stop`] or drop.

use crate::error::{Error, Result};
use crate::http::MediaServer;
use crate::roon::client::{EXTENSION_NAME, RoonClient, RoonVolume, RoonZone};
use crate::sonos::{HEAD_START, local_ip_for};
use crate::stream::Encoding;
use crate::workdir::WorkDir;
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::source::{Source, khz};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Maximum PCM sample rate sent to Roon Core as FLAC.
pub const MAX_RATE: u32 = 192_000;

#[derive(Debug)]
struct Track {
    url: String,
    file: PathBuf,
    encoding: Option<Encoding>,
    paused: bool,
    seen_playing: bool,
    position: Duration,
    last_tick: Instant,
    started: Instant,
}

/// Grace period before a zone that never reported `"playing"` is considered stalled.
const START_GRACE: Duration = Duration::from_secs(30);

/// Plays tracks through one Roon zone via the official `com.roonlabs.audioinput:1` extension API.
#[derive(Debug)]
pub struct RoonRenderer {
    client: Arc<RoonClient>,
    zone: RoonZone,
    session_id: Option<String>,
    server: Option<MediaServer>,
    dir: Option<WorkDir>,
    track: Option<Track>,
    tracks: u64,
}

impl RoonRenderer {
    /// Creates a renderer bound to a paired `client` and target `zone`.
    pub fn new(client: Arc<RoonClient>, zone: RoonZone) -> RoonRenderer {
        RoonRenderer { client, zone, session_id: None, server: None, dir: None, track: None, tracks: 0 }
    }

    /// The zone's current volume descriptor when the zone exposes non-fixed volume control.
    pub fn zone_volume(&self) -> Option<RoonVolume> {
        let z = self.client.zone_by_id(&self.zone.zone_id).unwrap_or_else(|| self.zone.clone());
        z.controllable_output().and_then(|o| o.volume.clone())
    }

    /// Sets the zone's volume through Roon's transport service when permitted by the output.
    pub fn set_volume(&self, value: f64) -> Result<()> {
        let z = self.client.zone_by_id(&self.zone.zone_id).unwrap_or_else(|| self.zone.clone());
        let out = z.controllable_output().ok_or_else(|| Error::Refused {
            action: "change_volume".to_owned(),
            detail: "zone has fixed volume".to_owned(),
        })?;
        let vol = out.volume.as_ref().ok_or_else(|| Error::Refused {
            action: "change_volume".to_owned(),
            detail: "zone has fixed volume".to_owned(),
        })?;
        if !vol.supports_absolute() {
            return Err(Error::Refused {
                action: "change_volume".to_owned(),
                detail: format!("volume type {:?} does not support absolute values", vol.kind),
            });
        }
        let clamped = match (vol.min, vol.max) {
            (Some(lo), Some(hi)) => value.clamp(lo, hi),
            _ => value,
        };
        self.client.change_volume(&out.output_id, "absolute", clamped)
    }

    /// Mutes or unmutes the zone through Roon's transport service when permitted by the output.
    pub fn set_muted(&self, muted: bool) -> Result<()> {
        let z = self.client.zone_by_id(&self.zone.zone_id).unwrap_or_else(|| self.zone.clone());
        let out = z.controllable_output().ok_or_else(|| Error::Refused {
            action: "mute".to_owned(),
            detail: "zone has fixed volume".to_owned(),
        })?;
        self.client.mute_output(&out.output_id, if muted { "mute" } else { "unmute" })
    }

    /// The active `audioinput:1` session ID, if a session is open.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn server(&mut self) -> Result<&MediaServer> {
        if self.server.is_none() {
            let ip = local_ip_for(self.client.authority())?;
            self.server = Some(MediaServer::bind(ip)?);
        }
        self.server.as_ref().ok_or_else(|| Error::Protocol("media server".to_owned()))
    }

    fn ensure_session(&mut self) -> Result<String> {
        if let Some(id) = &self.session_id {
            return Ok(id.clone());
        }
        let id = self.client.begin_session(&self.zone.zone_id, EXTENSION_NAME)?;
        self.session_id = Some(id.clone());
        Ok(id)
    }

    fn begin(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        if !self.client.is_alive() {
            return Err(Error::OutputUnavailable("Roon Core disconnected".to_owned()));
        }
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("roon")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, file) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let src_info = source.info().clone();
        let is_dsd = matches!(src_info.encoding, dsdamp_engine::source::Encoding::Dsd { .. });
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
        let url = match self.server() {
            Ok(s) => s.publish_growing(file.clone(), "audio/flac", "flac", Some(encoding.growth())),
            Err(e) => {
                drop(encoding);
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let session_id = match self.ensure_session() {
            Ok(id) => id,
            Err(e) => {
                if let Some(s) = &self.server {
                    s.withdraw(&url);
                }
                drop(encoding);
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let subtitle = EXTENSION_NAME.to_owned();
        if let Err(e) = self.client.play_audio_input(&session_id, &url, &src_info.title, &subtitle) {
            if let Some(s) = &self.server {
                s.withdraw(&url);
            }
            drop(encoding);
            let _ = std::fs::remove_file(&file);
            return Err(e);
        }
        let now = Instant::now();
        self.track = Some(Track {
            url,
            file,
            encoding: Some(encoding),
            paused: false,
            seen_playing: false,
            position: Duration::ZERO,
            last_tick: now,
            started: now,
        });
        let fmt = if is_dsd {
            format!("FLAC 24-bit {} (DSD to PCM), {} ch", khz(enc.rate), enc.channels)
        } else {
            format!("FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels)
        };
        let mut info = OutputInfo::new(format!("Roon {}", self.zone.display_name), fmt);
        info.rate = Some(enc.rate);
        if enc.rate != src_info.rate && !is_dsd {
            info.resampled_from = Some(src_info.rate);
        }
        Ok(info)
    }

    fn release_track(&mut self) {
        if let Some(mut t) = self.track.take() {
            if let Some(s) = &self.server {
                s.withdraw(&t.url);
            }
            drop(t.encoding.take());
            let _ = std::fs::remove_file(&t.file);
        }
    }
}

impl Drop for RoonRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Renderer for RoonRenderer {
    fn name(&self) -> String {
        format!("Roon {}", self.zone.display_name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        // Keep the audioinput session open across consecutive tracks; only replace the stream.
        self.release_track();
        self.begin(source).map_err(|e| {
            self.release_track();
            e.into()
        })
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        if self.track.is_none() {
            return Ok(());
        }
        let action = if paused { "pause" } else { "play" };
        self.client.control_transport(&self.zone.zone_id, action)?;
        if let Some(t) = &mut self.track {
            t.paused = paused;
            t.last_tick = Instant::now();
        }
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(sid) = self.session_id.take() {
            let _ = self.client.end_session(&sid);
        }
        self.release_track();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        if !self.client.is_alive() {
            return Err(Error::OutputUnavailable("Roon Core disconnected".to_owned()).into());
        }
        let zone_state = self.client.zone_by_id(&self.zone.zone_id).map(|z| z.state);
        let Some(t) = &mut self.track else {
            return Ok(Progress::default());
        };
        if let Some(enc) = &t.encoding {
            enc.check()?;
        }
        let now = Instant::now();
        let dt = now.saturating_duration_since(t.last_tick);
        t.last_tick = now;

        let mut finished = false;
        if let Some(state) = zone_state.as_deref() {
            match state {
                "playing" => {
                    t.seen_playing = true;
                    t.paused = false;
                }
                "paused" => {
                    t.paused = true;
                }
                "stopped" if t.seen_playing => {
                    finished = true;
                }
                _ => {}
            }
            if !t.seen_playing && t.started.elapsed() > START_GRACE {
                return Err(
                    Error::Protocol(format!("Roon zone did not start playing (state {state})")).into()
                );
            }
        }
        if !t.paused && t.seen_playing {
            t.position = t.position.saturating_add(dt);
        }
        Ok(Progress::new(t.position, finished))
    }
}
