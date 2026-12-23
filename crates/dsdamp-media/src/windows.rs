//! The system media transport controls (SMTC): the media keys, and the panel beside the
//! volume and on the lock screen.
//!
//! A `MediaPlayer` that plays nothing owns them. The usual way asks for the controls of a
//! window, which needs `unsafe` and which a program in a terminal does not have.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dsdamp_control::Status;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::core::{HSTRING, Result};

use crate::model::{Change, Now, Request};
use crate::run::Shared;

/// The controls, and the player that owns them.
#[derive(Clone, Debug)]
pub struct Published {
    player: MediaPlayer,
    controls: SystemMediaTransportControls,
}

impl Published {
    pub fn connect(shared: &Arc<Shared>, _address: Option<&str>) -> Result<Published> {
        let player = MediaPlayer::new()?;
        // Otherwise the idle player answers the keys itself.
        player.CommandManager()?.SetIsEnabled(false)?;
        let controls = player.SystemMediaTransportControls()?;
        let this = Published { player, controls };
        let on_button = shared.clone();
        this.controls.ButtonPressed(&TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_, args| {
            if let Some(request) = args.as_ref().map(|a| a.Button()).transpose()?.and_then(request) {
                on_button.request(request);
            }
            Ok(())
        }))?;
        let on_seek = shared.clone();
        this.controls.PlaybackPositionChangeRequested(&TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                let micros = args.RequestedPlaybackPosition()?.Duration / 10;
                let track = on_seek.model().now().track;
                if let Some(track) = track {
                    on_seek.request(Request::SetPosition { id: track.id, micros });
                }
            }
            Ok(())
        }))?;
        let (now, position) = {
            let model = shared.model();
            (model.now(), model.position(Instant::now()))
        };
        this.show(&now)?;
        this.show_track(&now)?;
        this.show_position(&now, position)?;
        Ok(this)
    }

    /// Shows what changed. Controls that went away need no answer.
    pub fn update(&self, shared: &Shared, change: &Change) {
        let position = shared.model().position(Instant::now());
        let _ = self.try_update(change, position);
    }

    fn try_update(&self, change: &Change, position: Duration) -> Result<()> {
        self.show(&change.after)?;
        if change.before.track != change.after.track {
            self.show_track(&change.after)?;
        }
        self.show_position(&change.after, position)
    }

    fn show(&self, now: &Now) -> Result<()> {
        let c = &self.controls;
        c.SetIsEnabled(true)?;
        c.SetIsPlayEnabled(now.can_play)?;
        c.SetIsPauseEnabled(now.can_play)?;
        c.SetIsStopEnabled(now.can_play)?;
        c.SetIsNextEnabled(now.can_next)?;
        c.SetIsPreviousEnabled(now.can_previous)?;
        c.SetPlaybackStatus(match now.status {
            Status::Playing => MediaPlaybackStatus::Playing,
            Status::Paused => MediaPlaybackStatus::Paused,
            _ => MediaPlaybackStatus::Stopped,
        })
    }

    fn show_track(&self, now: &Now) -> Result<()> {
        let display = self.controls.DisplayUpdater()?;
        display.ClearAll()?;
        if let Some(track) = &now.track {
            display.SetType(MediaPlaybackType::Music)?;
            let music = display.MusicProperties()?;
            music.SetTitle(&HSTRING::from(track.title.as_str()))?;
            music.SetArtist(&HSTRING::from(track.artist.as_deref().unwrap_or_default()))?;
        }
        display.Update()
    }

    fn show_position(&self, now: &Now, position: Duration) -> Result<()> {
        let length = now.track.as_ref().and_then(|t| t.length).unwrap_or_default();
        let end = if now.can_seek { length } else { Duration::ZERO };
        let line = SystemMediaTransportControlsTimelineProperties::new()?;
        line.SetStartTime(span(Duration::ZERO))?;
        line.SetMinSeekTime(span(Duration::ZERO))?;
        line.SetEndTime(span(length))?;
        line.SetMaxSeekTime(span(end))?;
        line.SetPosition(span(position.min(length)))?;
        self.controls.UpdateTimelineProperties(&line)
    }

    /// Takes the controls off the screen.
    pub fn close(self) {
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.player.Close();
    }
}

fn request(button: Button) -> Option<Request> {
    Some(match button {
        Button::Play => Request::Play,
        Button::Pause => Request::Pause,
        Button::Stop => Request::Stop,
        Button::Next => Request::Next,
        Button::Previous => Request::Previous,
        _ => return None,
    })
}

/// WinRT counts in steps of 100 ns.
fn span(d: Duration) -> TimeSpan {
    TimeSpan { Duration: i64::try_from(d.as_nanos() / 100).unwrap_or(i64::MAX) }
}
