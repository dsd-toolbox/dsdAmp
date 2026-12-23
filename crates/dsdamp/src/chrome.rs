//! What the window itself remembers between runs: the skin, the zoom, which windows are open
//! or rolled up, and where the window stood. It is this front end's own (AGENTS.md), in a file
//! of its own beside the core's settings.

use dsdamp_control::settings::{Autosave, Document, Report, SavedPath, Store};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The file's name.
pub const FILE: &str = "window.json";
/// The smallest and largest zoom.
const ZOOM: (f64, f64) = (1.0, 4.0);

/// Which of the docked windows are open, and which are rolled up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub main_shade: bool,
    pub equalizer: bool,
    pub equalizer_shade: bool,
    pub playlist: bool,
    pub playlist_shade: bool,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout {
            main_shade: false,
            equalizer: true,
            equalizer_shade: false,
            playlist: true,
            playlist_shade: false,
        }
    }
}

/// The saved window state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chrome {
    /// The skin file; the built-in skin without one.
    pub skin: Option<SavedPath>,
    pub zoom: f64,
    pub layout: Layout,
    /// The window's top left corner in the desktop's physical pixels. Wayland does not tell.
    pub position: Option<(i32, i32)>,
}

impl Default for Chrome {
    fn default() -> Chrome {
        Chrome { skin: None, zoom: 2.0, layout: Layout::default(), position: None }
    }
}

impl Document for Chrome {
    const VERSION: u64 = 1;
    const MAX_BYTES: usize = 64 << 10;

    fn sanitise(&mut self) {
        self.zoom =
            if self.zoom.is_finite() { self.zoom.clamp(ZOOM.0, ZOOM.1) } else { Chrome::default().zoom };
        if let Some(skin) = &mut self.skin {
            skin.sanitise();
        }
    }
}

impl Chrome {
    /// Puts the flags the user gave over the saved values. `--skin none` is the built-in skin.
    pub fn flags(&mut self, skin: Option<PathBuf>, zoom: Option<f64>) {
        if let Some(skin) = skin {
            self.skin = (skin.as_os_str() != "none").then(|| SavedPath::new(&skin));
        }
        if let Some(zoom) = zoom {
            self.zoom = zoom;
        }
        self.sanitise();
    }
}

/// The window state, saved when it changes.
#[derive(Debug, Default)]
pub struct Keeper {
    now: Chrome,
    file: Option<Autosave<Chrome>>,
}

impl Keeper {
    /// Reads the window state from `store`, and what to tell the user about the file, if
    /// anything. Without a store nothing is kept.
    pub fn open(store: Option<Store>, report: Report) -> (Keeper, Option<String>) {
        let Some(store) = store else { return (Keeper::default(), None) };
        let loaded = store.load::<Chrome>();
        let now = loaded.document;
        if !loaded.writable {
            return (Keeper { now, file: None }, loaded.problem);
        }
        match Autosave::start(store, now.clone(), report) {
            Ok(file) => (Keeper { now, file: Some(file) }, loaded.problem),
            Err(e) => (Keeper { now, file: None }, Some(format!("the window state is not saved: {e}"))),
        }
    }

    /// The state now.
    pub fn get(&self) -> &Chrome {
        &self.now
    }

    /// Changes the state, and saves it soon if that made a difference.
    pub fn change(&mut self, change: impl FnOnce(&mut Chrome)) {
        let before = self.now.clone();
        change(&mut self.now);
        if self.now != before {
            if let Some(file) = &self.file {
                file.save(self.now.clone());
            }
        }
    }
}

/// Whether a window at `at` can be seen and dragged on one of `screens` (left, top, width,
/// height): the start of its title bar is on it. A screen may be gone since the last run.
pub fn reachable(at: (i32, i32), screens: impl IntoIterator<Item = (i32, i32, u32, u32)>) -> bool {
    let (x, y) = (i64::from(at.0) + 40, i64::from(at.1) + 7);
    screens.into_iter().any(|(left, top, w, h)| {
        let (left, top) = (i64::from(left), i64::from(top));
        (left..left + i64::from(w)).contains(&x) && (top..top + i64::from(h)).contains(&y)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsdamp_control::settings::{decode, encode};

    #[test]
    fn state_is_saved_and_flags_win() {
        let dir = std::env::temp_dir().join(format!("dsdamp-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::at(dir.join(FILE));
        let quiet = || Box::new(|_: &str| {});
        let (mut keeper, problem) = Keeper::open(Some(store.clone()), quiet());
        assert_eq!((keeper.get(), problem), (&Chrome::default(), None));
        keeper.change(|c| c.flags(Some("My.wsz".into()), Some(9.0)));
        keeper.change(|c| {
            c.layout.equalizer = false;
            c.position = Some((-5, 70));
        });
        drop(keeper);

        let (mut keeper, _) = Keeper::open(Some(store.clone()), quiet());
        let skin = std::path::absolute("My.wsz").unwrap();
        assert_eq!(keeper.get().skin.as_ref().unwrap().to_path(), skin);
        assert_eq!((keeper.get().zoom, keeper.get().position), (4.0, Some((-5, 70))));
        assert!(!keeper.get().layout.equalizer && keeper.get().layout.playlist);
        // No flags keep the saved values; a flag replaces only its own.
        keeper.change(|c| c.flags(None, None));
        assert_eq!(keeper.get().zoom, 4.0);
        keeper.change(|c| c.flags(Some("none".into()), None));
        assert_eq!((&keeper.get().skin, keeper.get().zoom), (&None, 4.0));
        drop(keeper);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hostile_files_give_a_usable_state() {
        for bad in ["", "[]", "{\"version\":1,\"zoom\":\"big\"}", "{\"version\":1,\"position\":[1e99,0]}"] {
            assert!(decode::<Chrome>(bad.as_bytes()).is_err(), "{bad}");
        }
        let c: Chrome = decode(br#"{"version":1,"zoom":-1e300,"more":[1]}"#).unwrap();
        assert_eq!(c, Chrome { zoom: 1.0, ..Chrome::default() });
        assert_eq!(decode::<Chrome>(&encode(&c).unwrap().0).unwrap(), c);
    }

    #[test]
    fn a_window_off_every_screen_is_not_reachable() {
        let screens = [(0, 0, 1920, 1080), (-1280, 0, 1280, 1024)];
        assert!(reachable((100, 100), screens));
        assert!(reachable((-1300, 0), screens));
        for off in [(1900, 10), (0, 1080), (-32000, -32000), (i32::MAX, i32::MIN)] {
            assert!(!reachable(off, screens), "{off:?}");
        }
        assert!(!reachable((0, 0), []));
    }
}
