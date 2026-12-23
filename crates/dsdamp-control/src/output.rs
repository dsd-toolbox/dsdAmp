//! Which outputs there are and how one is named: the identifier a front end shows, stores and
//! sends in [`Command::SwitchOutput`], opening the output it names, and the list a menu draws.

use crate::{Command, Error, OpenOutput, Opened, Result, State};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// The longest device part of an [`OutputId`], in bytes.
const MAX_DEVICE: usize = 256;

/// A way to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OutputKind {
    /// The system's default output.
    System,
    /// A Sonos speaker.
    Sonos,
    /// A Chromecast or other Cast device.
    Cast,
    /// A Roon zone.
    Roon,
    /// A SlimProto player.
    Slimproto,
    /// A UPnP AV MediaRenderer.
    Upnp,
    /// An AirPlay 1 receiver.
    Airplay,
    /// Nothing, at real-time pace.
    Null,
}

impl OutputKind {
    const ALL: [OutputKind; 8] = [
        OutputKind::System,
        OutputKind::Sonos,
        OutputKind::Cast,
        OutputKind::Roon,
        OutputKind::Slimproto,
        OutputKind::Upnp,
        OutputKind::Airplay,
        OutputKind::Null,
    ];

    /// The word used in an [`OutputId`] and for `--output`.
    pub fn as_str(self) -> &'static str {
        match self {
            OutputKind::System => "system",
            OutputKind::Sonos => "sonos",
            OutputKind::Cast => "cast",
            OutputKind::Roon => "roon",
            OutputKind::Slimproto => "slimproto",
            OutputKind::Upnp => "upnp",
            OutputKind::Airplay => "airplay",
            OutputKind::Null => "null",
        }
    }

    /// The name for display.
    pub fn label(self) -> &'static str {
        match self {
            OutputKind::System => "System",
            OutputKind::Sonos => "Sonos",
            OutputKind::Cast => "Cast",
            OutputKind::Roon => "Roon",
            OutputKind::Slimproto => "SlimProto",
            OutputKind::Upnp => "UPnP",
            OutputKind::Airplay => "AirPlay",
            OutputKind::Null => "Null",
        }
    }
}

/// Names an output: its kind and, for a device on the network, which one. As text it is
/// `kind` or `kind:device`, for example `system` or `sonos:RINCON_000E58A0B1C201400`; it
/// serialises as that text.
///
/// The device is the identifier the device itself keeps (Sonos, UPnP, SlimProto) or its name
/// (Cast, AirPlay, a Roon zone). A name is accepted for every kind. Without a device, the only
/// one on the network is meant.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OutputId {
    kind: OutputKind,
    device: Option<String>,
}

impl OutputId {
    /// The output of `kind`, at `device` when one is named.
    pub fn new(kind: OutputKind, device: Option<&str>) -> OutputId {
        OutputId { kind, device: device.filter(|d| !d.is_empty()).map(str::to_owned) }
    }

    /// The kind.
    pub fn kind(&self) -> OutputKind {
        self.kind
    }

    /// The device's identifier or name.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The command that moves playback here.
    pub fn switch(&self) -> Command {
        Command::SwitchOutput(self.to_string())
    }
}

impl fmt::Display for OutputId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind.as_str())?;
        match &self.device {
            Some(d) => write!(f, ":{d}"),
            None => Ok(()),
        }
    }
}

impl FromStr for OutputId {
    type Err = Error;

    fn from_str(text: &str) -> Result<OutputId> {
        let (kind, device) = match text.split_once(':') {
            Some((kind, device)) => (kind, Some(device)),
            None => (text, None),
        };
        let kind = OutputKind::ALL.into_iter().find(|k| k.as_str() == kind);
        let named =
            device.is_none_or(|d| !d.is_empty() && d.len() <= MAX_DEVICE && !d.chars().any(char::is_control));
        match kind {
            Some(kind) if named => Ok(OutputId { kind, device: device.map(str::to_owned) }),
            _ => Err(Error::Unsupported("not the name of an output".to_owned())),
        }
    }
}

impl TryFrom<String> for OutputId {
    type Error = Error;

    fn try_from(text: String) -> Result<OutputId> {
        text.parse()
    }
}

impl From<OutputId> for String {
    fn from(id: OutputId) -> String {
        id.to_string()
    }
}

/// Opens outputs by the text of their [`OutputId`]: what a [`Session`](crate::Session) uses.
pub(crate) fn opener() -> OpenOutput {
    Arc::new(|id| open(&id.parse()?))
}

/// Opens the output `id` names. Discovery and pairing take seconds, up to a minute for a Roon
/// Core that waits for approval. The answer carries the exact identifier of what was opened.
pub fn open(id: &OutputId) -> Result<Opened> {
    match id.kind {
        OutputKind::Null => Ok(opened(id.kind, None, super::outputs::null())),
        #[cfg(feature = "system")]
        OutputKind::System => Ok(opened(id.kind, None, super::outputs::system())),
        #[cfg(feature = "network")]
        OutputKind::Sonos
        | OutputKind::Cast
        | OutputKind::Roon
        | OutputKind::Slimproto
        | OutputKind::Upnp
        | OutputKind::Airplay => network::open(id.kind, id.device()),
        #[cfg(not(all(feature = "system", feature = "network")))]
        kind => Err(Error::Unsupported(format!("this build has no {} output", kind.label()))),
    }
}

fn opened(kind: OutputKind, device: Option<&str>, renderer: Box<dyn crate::Renderer>) -> Opened {
    Opened { id: OutputId::new(kind, device).to_string(), renderer }
}

/// One output in a list.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputEntry {
    /// What to switch to.
    pub id: OutputId,
    /// The name for display.
    pub name: String,
    /// The model or a note. May be empty.
    pub detail: String,
}

impl OutputEntry {
    /// An entry for a list.
    pub fn new(id: OutputId, name: impl Into<String>, detail: impl Into<String>) -> OutputEntry {
        OutputEntry { id, name: name.into(), detail: detail.into() }
    }

    /// One line for display.
    pub fn describe(&self) -> String {
        let kind = self.id.kind.label();
        match (self.id.kind, self.detail.is_empty()) {
            (OutputKind::System | OutputKind::Null, _) => self.name.clone(),
            (_, true) => format!("{} ({kind})", self.name),
            (_, false) => format!("{} ({kind}, {})", self.name, self.detail),
        }
    }

    /// Whether playback uses this output now.
    pub fn is_current(&self, state: &State) -> bool {
        state.output_id == self.id.to_string()
    }

    /// Whether playback is moving to this output.
    pub fn is_opening(&self, state: &State) -> bool {
        state.switching_to.as_ref().is_some_and(|to| *to == self.id.to_string())
    }
}

/// Finds the outputs of one kind. Runs on a thread of its own and may block.
pub type Search = Box<dyn FnOnce() -> Result<Vec<OutputEntry>> + Send>;

/// The outputs to choose from, filling up while discovery runs. Each kind is looked for on its
/// own thread, and one that fails does not hold up the others. Entries are only ever added at
/// the end, so a row does not move under the pointer.
#[derive(Debug)]
pub struct OutputList {
    entries: Vec<OutputEntry>,
    searching: Vec<OutputKind>,
    failed: Vec<(OutputKind, String)>,
    found: Receiver<(OutputKind, Result<Vec<OutputEntry>>)>,
}

impl OutputList {
    /// Starts looking for every output this build can use. Returns at once.
    pub fn discover() -> OutputList {
        let mut known = Vec::new();
        if cfg!(feature = "system") {
            known.push(OutputEntry::new(
                OutputId::new(OutputKind::System, None),
                "System default output",
                "",
            ));
        }
        #[cfg(feature = "network")]
        {
            let (more, searches) = network::searches();
            known.extend(more);
            OutputList::start(known, searches)
        }
        #[cfg(not(feature = "network"))]
        OutputList::start(known, Vec::new())
    }

    /// A list that begins with `known` and runs `searches`.
    pub fn start(known: Vec<OutputEntry>, searches: Vec<(OutputKind, Search)>) -> OutputList {
        let (tx, found) = mpsc::channel();
        let mut list = OutputList { entries: known, searching: Vec::new(), failed: Vec::new(), found };
        for (kind, search) in searches {
            let tx = tx.clone();
            let thread = std::thread::Builder::new()
                .name(format!("dsdamp-find-{}", kind.as_str()))
                // The list may be gone by then; nobody wants the answer any more.
                .spawn(move || drop(tx.send((kind, search()))));
            match thread {
                Ok(_) => list.searching.push(kind),
                Err(e) => list.failed.push((kind, e.to_string())),
            }
        }
        list
    }

    /// Takes in what discovery has found since the last call, and the output `state` uses if
    /// it is not listed. Never blocks. Returns whether the list changed.
    pub fn poll(&mut self, state: &State) -> bool {
        let mut changed = false;
        loop {
            match self.found.try_recv() {
                Ok((kind, result)) => {
                    self.searching.retain(|k| *k != kind);
                    match result {
                        Ok(entries) => entries.into_iter().for_each(|e| self.add(e)),
                        Err(e) => self.failed.push((kind, e.to_string())),
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // A search that ended without an answer panicked.
                    for kind in self.searching.drain(..) {
                        self.failed.push((kind, "the search stopped".to_owned()));
                        changed = true;
                    }
                    break;
                }
            }
        }
        if !self.entries.iter().any(|e| e.is_current(state)) {
            if let Ok(id) = state.output_id.parse::<OutputId>() {
                self.entries.push(OutputEntry::new(id, state.renderer.clone(), ""));
                changed = true;
            }
        }
        changed
    }

    fn add(&mut self, entry: OutputEntry) {
        match self.entries.iter_mut().find(|e| e.id == entry.id) {
            // Listed as the output in use before it was found: now its own name is known.
            Some(known) => *known = entry,
            None => self.entries.push(entry),
        }
    }

    /// The outputs found so far.
    pub fn entries(&self) -> &[OutputEntry] {
        &self.entries
    }

    /// The kinds still being looked for.
    pub fn searching(&self) -> &[OutputKind] {
        &self.searching
    }

    /// The kinds that could not be looked for, and why.
    pub fn failed(&self) -> &[(OutputKind, String)] {
        &self.failed
    }

    /// One line on the search for a menu: what is still being looked for or has failed.
    /// `None` once every kind has answered.
    pub fn status(&self) -> Option<String> {
        if !self.searching.is_empty() {
            return Some("Searching the network...".to_owned());
        }
        let kinds: Vec<&str> = self.failed.iter().map(|(kind, _)| kind.label()).collect();
        (!kinds.is_empty()).then(|| format!("Search failed: {}", kinds.join(", ")))
    }
}

#[cfg(feature = "network")]
mod network {
    use super::{OutputEntry, OutputId, OutputKind, Search, opened};
    use crate::{Error, Opened, Result, outputs};
    use dsdamp_netout::{airplay, cast, roon, slimproto, sonos, upnp_renderer};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex, PoisonError, Weak};
    use std::time::Duration;

    /// How long opening waits for a SlimProto player to connect.
    const PLAYER_WAIT: Duration = Duration::from_secs(5);

    pub(super) fn open(kind: OutputKind, device: Option<&str>) -> Result<Opened> {
        Ok(match kind {
            OutputKind::Sonos => {
                let all = sonos::discover(outputs::DISCOVERY)?;
                let found = by_id(&all, device, |d| &d.uuid);
                let d = found.map_or_else(|| sonos::find_among(&all, device), Ok)?;
                let id = d.uuid.clone();
                opened(kind, Some(&id), Box::new(sonos::SonosRenderer::with_speakers(d, &all)))
            }
            OutputKind::Cast => {
                let d = cast::find(device, outputs::DISCOVERY)?;
                let id = d.name.clone();
                opened(kind, Some(&id), Box::new(cast::CastRenderer::new(d)))
            }
            OutputKind::Roon => {
                let cores = roon::discover(outputs::DISCOVERY)?;
                let core = roon::find_core_among(&cores, None)?;
                let store = roon::default_config_path();
                let client = Arc::new(roon::RoonClient::connect(&core.authority, store, roon::PAIR_TIMEOUT)?);
                let zone = client.find_zone(device)?;
                let id = zone.display_name.clone();
                opened(kind, Some(&id), Box::new(roon::RoonRenderer::new(client, zone)))
            }
            OutputKind::Slimproto => {
                let server = slimproto_server()?;
                let d = server.wait_for_player(device, PLAYER_WAIT)?;
                opened(kind, Some(&d.mac), Box::new(slimproto::SlimprotoRenderer::new(server, &d)))
            }
            OutputKind::Upnp => {
                let all = upnp_renderer::discover(outputs::DISCOVERY)?;
                let found = by_id(&all, device, |d| &d.uuid);
                let d = found.map_or_else(|| upnp_renderer::find_among(&all, device), Ok)?;
                let id = d.uuid.clone();
                opened(kind, Some(&id), Box::new(upnp_renderer::UpnpRenderer::new(d)))
            }
            OutputKind::Airplay => {
                let d = airplay::find(device, outputs::DISCOVERY)?;
                let id = d.name.clone();
                opened(kind, Some(&id), Box::new(airplay::AirPlayRenderer::new(d)))
            }
            OutputKind::System | OutputKind::Null => {
                return Err(Error::Unsupported("not a network output".to_owned()));
            }
        })
    }

    /// The device in `all` whose own identifier is `wanted`.
    fn by_id<T: Clone>(all: &[T], wanted: Option<&str>, id: impl Fn(&T) -> &str) -> Option<T> {
        all.iter().find(|d| wanted == Some(id(d))).cloned()
    }

    /// The SlimProto server in use. The port is the process's, so two outputs share one server:
    /// moving from one player to another must not wait for the first to let go of it.
    static SLIMPROTO: Mutex<Weak<slimproto::SlimprotoServer>> = Mutex::new(Weak::new());

    fn slimproto_server() -> Result<Arc<slimproto::SlimprotoServer>> {
        let mut current = SLIMPROTO.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(server) = current.upgrade() {
            return Ok(server);
        }
        let addr = SocketAddr::from(([0, 0, 0, 0], slimproto::DEFAULT_PORT));
        let server = slimproto::SlimprotoServer::bind_with_discovery(addr, addr, "dsdamp")?;
        *current = Arc::downgrade(&server);
        Ok(server)
    }

    /// What is known without searching, and the searches.
    pub(super) fn searches() -> (Vec<OutputEntry>, Vec<(OutputKind, Search)>) {
        fn entry(kind: OutputKind, device: &str, name: String, detail: String) -> OutputEntry {
            OutputEntry::new(OutputId::new(kind, Some(device)), name, detail)
        }
        // SlimProto players connect to us, and only while the server listens. Listing does not
        // open the port: with no server there is one entry that starts it.
        let server = SLIMPROTO.lock().unwrap_or_else(PoisonError::into_inner).upgrade();
        let players = server.map(|s| s.players()).unwrap_or_default();
        let known = if players.is_empty() {
            let any = OutputId::new(OutputKind::Slimproto, None);
            vec![OutputEntry::new(any, "Player that connects", "")]
        } else {
            let kind = OutputKind::Slimproto;
            players.into_iter().map(|d| entry(kind, &d.mac, d.name, d.model)).collect()
        };
        let searches: Vec<(OutputKind, Search)> = vec![
            (
                OutputKind::Sonos,
                Box::new(|| {
                    let all = outputs::sonos_speakers()?.into_iter();
                    Ok(all.map(|d| entry(OutputKind::Sonos, &d.uuid, d.name, d.model)).collect())
                }),
            ),
            (
                OutputKind::Cast,
                Box::new(|| {
                    let all = outputs::cast_devices()?.into_iter();
                    Ok(all.map(|d| entry(OutputKind::Cast, &d.name.clone(), d.name, d.model)).collect())
                }),
            ),
            (
                OutputKind::Upnp,
                Box::new(|| {
                    let all = outputs::upnp_renderers()?.into_iter();
                    Ok(all.map(|d| entry(OutputKind::Upnp, &d.uuid, d.name, d.model)).collect())
                }),
            ),
            (
                OutputKind::Airplay,
                Box::new(|| {
                    let all = outputs::airplay_devices()?.into_iter();
                    Ok(all.map(|d| entry(OutputKind::Airplay, &d.name.clone(), d.name, d.model)).collect())
                }),
            ),
            (
                OutputKind::Roon,
                Box::new(|| {
                    // A Core names its zones only to a paired extension, so the zone is left
                    // open here: the only one, or the error lists them.
                    let core = outputs::roon_cores()?.into_iter().next();
                    let any = OutputId::new(OutputKind::Roon, None);
                    Ok(core.map(|c| OutputEntry::new(any, c.name, c.version)).into_iter().collect())
                }),
            ),
        ];
        (known, searches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn entry(id: &str, name: &str) -> OutputEntry {
        OutputEntry::new(id.parse().unwrap(), name, "")
    }

    /// Polls until every search has answered.
    fn settle(list: &mut OutputList, state: &State) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !list.searching().is_empty() {
            assert!(Instant::now() < deadline, "still searching: {:?}", list.searching());
            list.poll(state);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn identifiers_round_trip_as_text_and_json() {
        for kind in OutputKind::ALL {
            for device in [None, Some("Living Room"), Some("aa:bb:cc:dd:ee:ff")] {
                let id = OutputId::new(kind, device);
                assert_eq!(id.to_string().parse::<OutputId>().unwrap(), id);
                let json = serde_json::to_string(&id).unwrap();
                assert_eq!(serde_json::from_str::<OutputId>(&json).unwrap(), id);
            }
        }
        assert_eq!(serde_json::to_string(&OutputId::new(OutputKind::System, None)).unwrap(), "\"system\"");
        assert_eq!(OutputId::new(OutputKind::Cast, Some("")).device(), None);
        for bad in ["", "tape", "Sonos", "sonos:", "sonos:a\nb", &format!("cast:{}", "x".repeat(257))] {
            assert!(bad.parse::<OutputId>().is_err(), "{bad:?}");
        }
        assert!(serde_json::from_str::<OutputId>("\"tape:1\"").is_err());
    }

    #[test]
    fn a_session_knows_its_output_and_reports_a_change_it_cannot_make() {
        let session = crate::Session::start_on(&OutputId::new(OutputKind::Null, None)).unwrap();
        assert_eq!(session.state().output_id, "null");
        let events = session.subscribe();
        session.send(Command::SwitchOutput("tape".to_owned())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let crate::Event::OutputSwitchFailed { output, error } = events.recv_timeout(left).unwrap() {
                assert_eq!(output, "tape");
                break error;
            }
        };
        assert!(error.contains("not the name of an output"), "{error}");
        session.send(OutputId::new(OutputKind::Null, None).switch()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((session.state().output_id.as_str(), session.state().switching_to), ("null", None));
        assert!(!events.try_iter().any(|e| matches!(e, crate::Event::OutputSwitchFailed { .. })));
    }

    #[test]
    fn results_arrive_as_found_and_a_failure_stays_with_its_kind() {
        let (go, wait) = mpsc::channel::<()>();
        let searches: Vec<(OutputKind, Search)> = vec![
            (OutputKind::Cast, Box::new(|| Ok(vec![entry("cast:TV", "TV")]))),
            (OutputKind::Upnp, Box::new(|| Err(Error::Renderer("no multicast".to_owned())))),
            (OutputKind::Airplay, Box::new(|| panic!("a bug in one search"))),
            (
                OutputKind::Sonos,
                Box::new(move || {
                    let _ = wait.recv();
                    Ok(vec![entry("sonos:R1", "Kitchen")])
                }),
            ),
        ];
        let mut list = OutputList::start(vec![entry("system", "System")], searches);
        let state = State::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while list.entries().len() < 2 || list.failed().is_empty() {
            assert!(Instant::now() < deadline, "{list:?}");
            list.poll(&state);
            std::thread::sleep(Duration::from_millis(2));
        }
        // The slow kind is still out; what was found is usable already.
        assert!(list.searching().contains(&OutputKind::Sonos));
        assert!(list.status().unwrap().contains("Searching"));
        go.send(()).unwrap();
        settle(&mut list, &state);
        let names: Vec<_> = list.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["System", "TV", "Kitchen"]);
        let mut failed: Vec<_> = list.failed().iter().map(|(k, _)| k.label()).collect();
        failed.sort_unstable();
        assert_eq!(failed, ["AirPlay", "UPnP"]);
        assert!(list.status().unwrap().contains("UPnP"));
    }

    #[test]
    fn the_output_in_use_is_listed_once() {
        let mut state = State::default();
        (state.output_id, state.renderer) = ("sonos:R1".to_owned(), "Sonos Kitchen".to_owned());
        let search: Search = Box::new(|| Ok(vec![entry("sonos:R1", "Kitchen"), entry("sonos:R2", "Bath")]));
        let mut list = OutputList::start(Vec::new(), vec![(OutputKind::Sonos, search)]);
        settle(&mut list, &state);
        let current: Vec<_> = list.entries().iter().map(|e| e.is_current(&state)).collect();
        assert_eq!(current, [true, false]);
        assert_eq!(list.entries()[0].name, "Kitchen");
        // A player started without an identifier marks nothing.
        state.output_id.clear();
        assert!(!list.poll(&state));
    }
}
