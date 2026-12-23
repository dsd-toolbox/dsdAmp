//! MPRIS 2.2: <https://specifications.freedesktop.org/mpris-spec/latest/>.
//!
//! The optional track list and playlists are not offered, and neither is `OpenUri`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsdamp_control::{Repeat, Status};
use zbus::blocking::{Connection, connection};
use zbus::fdo::{self, RequestNameFlags};
use zbus::interface;
use zbus::names::InterfaceName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::Action;
use crate::model::{Change, Now, Request, Track};
use crate::run::Shared;

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PREFIX: &str = "org.mpris.MediaPlayer2";
/// Track identifiers are this and the track's number.
const TRACKS: &str = "/org/dsdtoolbox/dsdamp/track/";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// How many more names are tried when the first two are taken: in a sandbox every instance may
/// have the same process number.
const MORE_NAMES: u32 = 16;

/// The connection to the session bus.
#[derive(Clone, Debug)]
pub struct Published(Connection);

impl Published {
    pub fn connect(shared: &Arc<Shared>, address: Option<&str>) -> zbus::Result<Published> {
        let builder = match address {
            Some(address) => connection::Builder::address(address)?,
            None => connection::Builder::session()?,
        };
        let connection = builder
            .serve_at(PATH, Root(shared.clone()))?
            .serve_at(PATH, Transport(shared.clone()))?
            .build()?;
        take_name(&connection, shared.player.name)?;
        Ok(Published(connection))
    }

    /// Tells the bus what changed. A bus that went away needs no answer.
    pub fn update(&self, _shared: &Shared, change: &Change) {
        let _ = self.try_update(change);
    }

    fn try_update(&self, change: &Change) -> zbus::Result<()> {
        let emitter = SignalEmitter::new(self.0.inner(), PATH)?;
        let changed = changed(&change.before, &change.after);
        if !changed.is_empty() {
            let name = InterfaceName::from_static_str(PLAYER)?;
            let none = Cow::Borrowed(&[][..]);
            zbus::block_on(fdo::Properties::properties_changed(&emitter, name, changed, none))?;
        }
        if let Some(to) = change.jumped {
            zbus::block_on(Transport::seeked(&emitter, micros(to)))?;
        }
        Ok(())
    }

    /// Leaves the bus, which takes the name back.
    pub fn close(self) {
        let _ = self.0.close();
    }
}

/// `org.mpris.MediaPlayer2.<name>`, or a name of its own for another running instance.
fn take_name(connection: &Connection, name: &str) -> zbus::Result<()> {
    let first = format!("{PREFIX}.{name}");
    let second = format!("{first}.instance{}", std::process::id());
    let more = (2..2 + MORE_NAMES).map(|n| format!("{second}_{n}"));
    for name in [first, second.clone()].into_iter().chain(more) {
        match connection.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()) {
            Err(zbus::Error::NameTaken) => {}
            answer => return answer.map(drop),
        }
    }
    Err(zbus::Error::NameTaken)
}

/// The properties in which `after` differs, with their new values.
fn changed(before: &Now, after: &Now) -> HashMap<&'static str, Value<'static>> {
    let mut out = HashMap::new();
    let mut put = |name, differs: bool, value: Value<'static>| {
        if differs {
            out.insert(name, value);
        }
    };
    put("PlaybackStatus", before.status != after.status, status(after.status).into());
    put("LoopStatus", before.repeat != after.repeat, loop_status(after.repeat).into());
    put("Shuffle", before.shuffle != after.shuffle, after.shuffle.into());
    put("Volume", before.volume != after.volume, after.volume.into());
    put("CanGoNext", before.can_next != after.can_next, after.can_next.into());
    put("CanGoPrevious", before.can_previous != after.can_previous, after.can_previous.into());
    put("CanPlay", before.can_play != after.can_play, after.can_play.into());
    put("CanPause", before.can_play != after.can_play, after.can_play.into());
    put("CanSeek", before.can_seek != after.can_seek, after.can_seek.into());
    put("Metadata", before.track != after.track, metadata(after.track.as_ref()).into());
    out
}

fn status(status: Status) -> &'static str {
    match status {
        Status::Playing => "Playing",
        Status::Paused => "Paused",
        _ => "Stopped",
    }
}

fn loop_status(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::All => "Playlist",
        Repeat::One => "Track",
        _ => "None",
    }
}

fn micros(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

fn track_id(track: Option<&Track>) -> ObjectPath<'static> {
    let path = track.map_or_else(|| NO_TRACK.to_owned(), |t| format!("{TRACKS}{}", t.id));
    // Both forms are valid paths.
    ObjectPath::try_from(path).unwrap_or_default()
}

fn metadata(track: Option<&Track>) -> HashMap<String, Value<'static>> {
    let mut out = HashMap::from([("mpris:trackid".to_owned(), Value::from(track_id(track)))]);
    let Some(track) = track else { return out };
    out.insert("xesam:title".to_owned(), track.title.clone().into());
    if let Some(artist) = &track.artist {
        out.insert("xesam:artist".to_owned(), vec![artist.clone()].into());
    }
    if let Some(length) = track.length {
        out.insert("mpris:length".to_owned(), micros(length).into());
    }
    if let Some(url) = &track.url {
        out.insert("xesam:url".to_owned(), url.clone().into());
    }
    out
}

/// `org.mpris.MediaPlayer2`: the program.
struct Root(Arc<Shared>);

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        if self.0.player.can_raise {
            self.0.act(Action::Raise);
        }
    }

    fn quit(&self) {
        self.0.act(Action::Quit);
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        self.0.player.can_raise
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &str {
        self.0.player.identity
    }

    /// Empty when there is none: an optional property can't be left out here.
    #[zbus(property(emits_changed_signal = "const"))]
    fn desktop_entry(&self) -> &str {
        self.0.player.desktop_entry.unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

/// `org.mpris.MediaPlayer2.Player`: the playback.
struct Transport(Arc<Shared>);

impl Transport {
    fn now(&self) -> Now {
        self.0.model().now()
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Transport {
    fn next(&self) {
        self.0.request(Request::Next);
    }

    fn previous(&self) {
        self.0.request(Request::Previous);
    }

    fn pause(&self) {
        self.0.request(Request::Pause);
    }

    fn play_pause(&self) {
        self.0.request(Request::PlayPause);
    }

    fn stop(&self) {
        self.0.request(Request::Stop);
    }

    fn play(&self) {
        self.0.request(Request::Play);
    }

    fn seek(&self, offset: i64) {
        self.0.request(Request::SeekBy(offset));
    }

    fn set_position(&self, track_id: OwnedObjectPath, position: i64) {
        let id = track_id.as_str().strip_prefix(TRACKS).and_then(|n| n.parse().ok());
        if let Some(id) = id {
            self.0.request(Request::SetPosition { id, micros: position });
        }
    }

    fn open_uri(&self, _uri: &str) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("dsdamp opens no addresses over MPRIS".to_owned()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        status(self.now().status)
    }

    #[zbus(property)]
    fn loop_status(&self) -> &str {
        loop_status(self.now().repeat)
    }

    #[zbus(property)]
    fn set_loop_status(&self, value: &str) -> zbus::Result<()> {
        let repeat = match value {
            "None" => Repeat::Off,
            "Track" => Repeat::One,
            "Playlist" => Repeat::All,
            _ => return Err(fdo::Error::InvalidArgs("None, Track or Playlist".to_owned()).into()),
        };
        self.0.request(Request::Repeat(repeat));
        Ok(())
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    /// Only the normal speed exists. MPRIS: zero acts like Pause.
    #[zbus(property)]
    fn set_rate(&self, value: f64) {
        if value == 0.0 {
            self.0.request(Request::Pause);
        }
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.now().shuffle
    }

    #[zbus(property)]
    fn set_shuffle(&self, value: bool) {
        self.0.request(Request::Shuffle(value));
    }

    #[zbus(property)]
    fn metadata(&self) -> fdo::Result<HashMap<String, OwnedValue>> {
        metadata(self.now().track.as_ref())
            .into_iter()
            .map(|(k, v)| Ok((k, OwnedValue::try_from(v)?)))
            .collect::<zbus::zvariant::Result<_>>()
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.now().volume
    }

    #[zbus(property)]
    fn set_volume(&self, value: f64) {
        self.0.request(Request::Volume(value));
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.0.model().position(Instant::now()))
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.now().can_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.now().can_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.now().can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.now().can_play
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.now().can_seek
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command as Process, Stdio};
    use std::sync::mpsc::{Receiver, Sender, channel};

    use dsdamp_control::{Command, Event, State};
    use zbus::blocking::Proxy;

    use super::*;
    use crate::Player;
    use crate::model::tests::playing;
    use crate::run::Running;

    const LONG: Duration = Duration::from_secs(10);

    /// A session bus of its own.
    struct Bus(Child, String);

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// `None`, and so a skipped test, where dbus-daemon is not installed.
    fn bus() -> Option<Bus> {
        let mut child = Process::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| eprintln!("skipped: no dbus-daemon ({e})"))
            .ok()?;
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
        Some(Bus(child, address.trim().to_owned()))
    }

    struct Fixture {
        running: Running,
        events: Sender<Event>,
        actions: Receiver<Action>,
    }

    fn start(address: &str, state: State) -> Fixture {
        let (events, rx) = channel();
        let (tx, actions) = channel();
        let player =
            Player { name: "dsdamp", identity: "dsdamp", desktop_entry: Some("x.y"), can_raise: false };
        let act = Box::new(move |a| tx.send(a).unwrap());
        let running = Running::start(player, state, rx, act, Some(address.to_owned())).unwrap();
        Fixture { running, events, actions }
    }

    fn names(client: &Connection) -> Vec<String> {
        let bus = fdo::DBusProxy::new(client.inner());
        let names = zbus::block_on(async { bus.await?.list_names().await }).unwrap();
        names.iter().map(|n| n.to_string()).filter(|n| n.starts_with(PREFIX)).collect()
    }

    fn wait_for(client: &Connection, count: usize) -> Vec<String> {
        let start = Instant::now();
        loop {
            let names = names(client);
            if names.len() == count {
                return names;
            }
            assert!(start.elapsed() < LONG, "{names:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_client_reads_controls_and_follows_the_player() {
        let Some(bus) = bus() else { return };
        let mut state = playing("bus", 60);
        state.status = Status::Paused;
        state.position = Duration::from_secs(20);
        let f = start(&bus.1, state.clone());
        let client = connection::Builder::address(bus.1.as_str()).unwrap().build().unwrap();
        let name = wait_for(&client, 1).remove(0);
        assert_eq!(name, "org.mpris.MediaPlayer2.dsdamp");
        let root = Proxy::new(&client, name.as_str(), PATH, PREFIX).unwrap();
        assert_eq!(root.get_property::<String>("Identity").unwrap(), "dsdamp");
        assert_eq!(root.get_property::<String>("DesktopEntry").unwrap(), "x.y");

        // Every property answers, and so does the introspection data.
        let player = Proxy::new(&client, name.as_str(), PATH, PLAYER).unwrap();
        let props = Proxy::new(&client, name.as_str(), PATH, "org.freedesktop.DBus.Properties").unwrap();
        let all: HashMap<String, OwnedValue> = props.call("GetAll", &(PLAYER,)).unwrap();
        assert_eq!(all.len(), 15, "{all:?}");
        let get = |name: &str| all[name].clone();
        assert_eq!(String::try_from(get("PlaybackStatus")).unwrap(), "Paused");
        assert_eq!(i64::try_from(get("Position")).unwrap(), 20_000_000);
        let data: HashMap<String, OwnedValue> = get("Metadata").try_into().unwrap();
        assert_eq!(i64::try_from(data["mpris:length"].clone()).unwrap(), 60_000_000);
        assert_eq!(String::try_from(data["xesam:title"].clone()).unwrap(), "a tone");
        let track = OwnedObjectPath::try_from(data["mpris:trackid"].clone()).unwrap();

        // Requests become commands; hostile ones become nothing.
        let sent = |command: Command| {
            assert_eq!(f.actions.recv_timeout(LONG).unwrap(), Action::Send(command));
        };
        player.call::<_, _, ()>("PlayPause", &()).unwrap();
        sent(Command::TogglePause);
        player.call::<_, _, ()>("Seek", &(-5_000_000i64,)).unwrap();
        sent(Command::Seek(Duration::from_secs(15)));
        let stale = ObjectPath::try_from(format!("{TRACKS}99")).unwrap();
        for (id, at) in [(&stale, 1), (&*track, -1), (&ObjectPath::try_from(NO_TRACK).unwrap(), 1)] {
            player.call::<_, _, ()>("SetPosition", &(id, i64::from(at))).unwrap();
        }
        player.call::<_, _, ()>("SetPosition", &(&track, 30_000_000i64)).unwrap();
        sent(Command::Seek(Duration::from_secs(30)));
        player.set_property("Volume", f64::NAN).unwrap();
        player.set_property("Volume", 7.5).unwrap();
        sent(Command::SetVolume(0.0));
        player.set_property("LoopStatus", "Track").unwrap();
        sent(Command::SetRepeat(Repeat::One));
        assert!(player.set_property("LoopStatus", "Sideways").is_err());
        assert!(player.call::<_, _, ()>("OpenUri", &("file:///etc/passwd",)).is_err());
        assert!(f.actions.try_recv().is_err());

        // Only what changed is announced.
        let mut seeks = player.receive_signal("Seeked").unwrap();
        let mut changes = props.receive_signal("PropertiesChanged").unwrap();
        state.repeat = Repeat::One;
        state.volume_db = 0.0;
        f.events.send(Event::State(state.clone())).unwrap();
        state.status = Status::Playing;
        f.events.send(Event::State(state.clone())).unwrap();
        let (_, changed, _): (String, HashMap<String, OwnedValue>, Vec<String>) =
            changes.next().unwrap().body().deserialize().unwrap();
        assert_eq!(changed.into_keys().collect::<Vec<_>>(), ["PlaybackStatus"]);
        f.events.send(Event::Position(Duration::from_secs(50))).unwrap();
        assert_eq!(seeks.next().unwrap().body().deserialize::<i64>().unwrap(), 50_000_000);

        // A second instance gets a name of its own, and leaving takes a name back at once.
        let second = start(&bus.1, State::default());
        let both = wait_for(&client, 2);
        let own = format!("{name}.instance{}", std::process::id());
        assert!(both.contains(&own), "{both:?}");
        drop(second.running);
        wait_for(&client, 1);
        drop(f.events);
        wait_for(&client, 0);
    }

    #[test]
    fn a_missing_or_silent_bus_holds_nothing_up() {
        let started = Instant::now();
        drop(start("unix:path=/nonexistent/bus", State::default()));
        // Accepts the connection and never answers.
        let path = std::env::temp_dir().join(format!("dsdamp-silent-bus-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let silent = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let f = start(&format!("unix:path={}", path.display()), State::default());
        let (_held, _) = silent.accept().unwrap();
        f.events.send(Event::State(State::default())).unwrap();
        drop(f.running);
        assert!(started.elapsed() < LONG);
        std::fs::remove_file(&path).unwrap();
    }
}
