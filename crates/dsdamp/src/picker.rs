//! The native file dialogs (rfd). A dialog is created on the event loop's thread, which macOS
//! asks for, and waited for on a thread of its own, so the window and playback go on.
//!
//! rfd answers a cancelled dialog and one that never opened the same way, and says what went
//! wrong only in the log. [`listen`] keeps that message, so the window can show it.

use std::path::PathBuf;
use std::sync::{Mutex, Once, PoisonError};

use dsdamp_control::folder;
use winit::window::Window;

/// What a dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One or more files: tracks, SACD ISOs, playlists.
    Files,
    /// A folder.
    Folder,
    /// A playlist file.
    Playlist,
}

/// How a dialog ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The chosen paths, at least one.
    Chosen(Vec<PathBuf>),
    /// Closed without a choice.
    Cancelled,
    /// No dialog could be shown, and why.
    Failed(String),
}

const PLAYLISTS: [&str; 3] = ["m3u", "m3u8", "pls"];

/// Opens a dialog for `kind`, in front of `parent` where the system can do that, and calls
/// `done` with the outcome on another thread. Call it on the event loop's thread.
///
/// # Errors
///
/// When the waiting thread can't start; `done` is not called then.
pub fn open(
    kind: Kind,
    parent: Option<&Window>,
    done: impl FnOnce(Outcome) + Send + 'static,
) -> std::io::Result<()> {
    listen();
    drop(take_failure());
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(window) = parent {
        dialog = dialog.set_parent(window);
    }
    let thread = std::thread::Builder::new().name("dsdamp-dialog".to_owned());
    match kind {
        Kind::Folder => {
            let folder = dialog.set_title("Open folder").pick_folder();
            thread.spawn(move || done(outcome(pollster::block_on(folder).map(|f| vec![f]))))?;
        }
        Kind::Files => {
            let known: Vec<&str> = folder::EXTENSIONS.into_iter().chain(PLAYLISTS).collect();
            let dialog = dialog
                .set_title("Open files")
                .add_filter("Music and playlists", &patterns(&known))
                .add_filter("Playlists", &patterns(&PLAYLISTS));
            let files = any_file(dialog).pick_files();
            thread.spawn(move || done(outcome(pollster::block_on(files))))?;
        }
        Kind::Playlist => {
            let dialog = dialog.set_title("Open playlist").add_filter("Playlists", &patterns(&PLAYLISTS));
            let file = dialog.pick_file();
            thread.spawn(move || done(outcome(pollster::block_on(file).map(|f| vec![f]))))?;
        }
    }
    Ok(())
}

/// The extensions a dialog filters on. Linux dialogs tell upper from lower case.
fn patterns(extensions: &[&str]) -> Vec<String> {
    let lower = extensions.iter().map(|e| (*e).to_owned());
    if cfg!(target_os = "linux") {
        lower.chain(extensions.iter().map(|e| e.to_uppercase())).collect()
    } else {
        lower.collect()
    }
}

/// The engine looks at what a file holds, not at its name, so any file may be picked. macOS
/// merges all filters into one, which this one would switch off.
fn any_file(dialog: rfd::AsyncFileDialog) -> rfd::AsyncFileDialog {
    if cfg!(target_os = "macos") { dialog } else { dialog.add_filter("All files", &["*"]) }
}

fn outcome(picked: Option<Vec<rfd::FileHandle>>) -> Outcome {
    let paths: Vec<PathBuf> = picked.unwrap_or_default().iter().map(|f| f.path().to_path_buf()).collect();
    if !paths.is_empty() {
        return Outcome::Chosen(paths);
    }
    take_failure().map_or(Outcome::Cancelled, Outcome::Failed)
}

/// The last error rfd logged when it had no dialog left to try.
static FAILURE: Mutex<Option<String>> = Mutex::new(None);

fn take_failure() -> Option<String> {
    FAILURE.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// Why no dialog was shown, when a logged error means that. On Linux rfd tries the desktop
/// portal and then zenity. The portal's error alone is not the end: zenity may have worked.
fn failure(target: &str, message: &str) -> Option<String> {
    let (_, why) = message.strip_prefix("Failed to pick").and_then(|m| m.split_once("with zenity: "))?;
    target.starts_with("rfd").then(|| format!("no desktop portal, and no zenity ({why})"))
}

struct Listener;

impl log::Log for Listener {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() == log::Level::Error && metadata.target().starts_with("rfd")
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if let Some(why) = failure(record.target(), &record.args().to_string()) {
            *FAILURE.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        }
    }

    fn flush(&self) {}
}

/// Installs the listener for rfd's errors, once. Nothing else in the program logs.
fn listen() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if log::set_logger(&Listener).is_ok() {
            log::set_max_level(log::LevelFilter::Error);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_filter_matches_the_core() {
        for e in PLAYLISTS {
            assert!(dsdamp_control::playlist_file::is_playlist(&PathBuf::from(format!("x.{e}"))), "{e}");
        }
        #[cfg(target_os = "linux")]
        assert_eq!(patterns(&["flac"]), ["flac", "FLAC"]);
    }

    #[test]
    fn only_the_last_resort_failing_is_a_failure() {
        let zenity = "Failed to pick files with zenity: No such file or directory (os error 2)";
        let why = failure("rfd::backend::xdg_desktop_portal", zenity).unwrap();
        assert_eq!(why, "no desktop portal, and no zenity (No such file or directory (os error 2))");
        assert_eq!(failure("rfd::backend::xdg_desktop_portal::portal", "OpenFile failed: x"), None);
        assert_eq!(failure("other", zenity), None);
    }

    /// The outcome of a real rfd call for each kind, in a child process whose environment has
    /// no session bus and, as `zenity`, only what `script` says.
    #[cfg(target_os = "linux")]
    fn outcomes(name: &str, script: Option<&str>) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = std::env::temp_dir().join(format!("dsdamp-picker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bin);
        std::fs::create_dir_all(&bin).unwrap();
        if let Some(script) = script {
            let zenity = bin.join("zenity");
            std::fs::write(&zenity, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "picker::tests::child_opens_dialogs", "--ignored", "--nocapture"])
            .env("PATH", &bin)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&bin);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    #[ignore = "run by the tests below, in a process of its own"]
    fn child_opens_dialogs() {
        for kind in [Kind::Files, Kind::Folder, Kind::Playlist] {
            let (tx, rx) = std::sync::mpsc::channel();
            open(kind, None, move |o| tx.send(o).unwrap()).unwrap();
            println!("{kind:?}={:?}", rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_dialog_that_can_not_open_says_why() {
        let out = outcomes("none", None);
        for kind in ["Files", "Folder", "Playlist"] {
            assert!(out.contains(&format!("{kind}=Failed(\"no desktop portal, and no zenity")), "{out}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancelled_dialog_is_not_a_failure() {
        let out = outcomes("cancel", Some("exit 1"));
        for kind in ["Files", "Folder", "Playlist"] {
            assert!(out.contains(&format!("{kind}=Cancelled")), "{out}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_choice_comes_back_as_paths() {
        let out = outcomes("chosen", Some("echo '/music/a b.flac'"));
        for kind in ["Files", "Folder", "Playlist"] {
            assert!(out.contains(&format!("{kind}=Chosen([\"/music/a b.flac\"])")), "{out}");
        }
    }
}
