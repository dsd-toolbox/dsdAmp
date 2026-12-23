//! Plays files into nothing with media keys and now playing, to try them on a desktop:
//! `cargo run -p dsdamp-media --example now_playing -- FILE...`

use std::sync::mpsc::channel;

use dsdamp_control::{Command, Session, outputs};
use dsdamp_media::{Action, Controls, Player};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let session = Session::start(outputs::null())?;
    session.send(Command::Open(std::env::args_os().skip(1).map(Into::into).collect()))?;
    let (tx, actions) = channel();
    let player = Player { name: "dsdamp", identity: "dsdamp", desktop_entry: None, can_raise: false };
    let events = session.subscribe();
    let _controls = Controls::start(player, session.state(), events, move |action| {
        let _ = tx.send(action);
    })?;
    for action in actions {
        println!("{action:?}");
        match action {
            Action::Send(command) => session.send(command)?,
            Action::Quit => break,
            _ => {}
        }
    }
    Ok(())
}
