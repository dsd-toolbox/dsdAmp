//! The name of every [`Command`], in one list.
//!
//! [`Command`] is `#[non_exhaustive]`, so another crate can't tell that a variant was added.
//! This crate can: the match below has no wildcard, so a new variant does not compile until it
//! is named here, and [`Command::NAMES`] then makes the transports' tests ask what they do
//! with it.

use crate::player::Command;

macro_rules! names {
    ($($variant:pat => $name:literal,)*) => {
        impl Command {
            /// The name of every command, in the order of the enum.
            pub const NAMES: &'static [&'static str] = &[$($name),*];

            /// This command's name. It is one of [`Self::NAMES`].
            pub fn name(&self) -> &'static str {
                match self {
                    $($variant => $name,)*
                }
            }
        }
    };
}

names! {
    Command::Open(_) => "open",
    Command::LoadQueue { .. } => "load_queue",
    Command::LoadSound(_) => "load_sound",
    Command::Play => "play",
    Command::Pause => "pause",
    Command::TogglePause => "toggle_pause",
    Command::Stop => "stop",
    Command::Next => "next",
    Command::Previous => "previous",
    Command::Seek(_) => "seek",
    Command::PlayIndex(_) => "play_index",
    Command::Enqueue(_) => "enqueue",
    Command::Remove(_) => "remove",
    Command::Move { .. } => "move",
    Command::SetVolume(_) => "set_volume",
    Command::SetBalance(_) => "set_balance",
    Command::SetMute(_) => "set_mute",
    Command::SetShuffle(_) => "set_shuffle",
    Command::ToggleShuffle => "toggle_shuffle",
    Command::SetRepeat(_) => "set_repeat",
    Command::CycleRepeat => "cycle_repeat",
    Command::SetEqEnabled(_) => "set_eq_enabled",
    Command::SetPreamp(_) => "set_preamp",
    Command::SetEqBand { .. } => "set_eq_band",
    Command::SetEqPreset(_) => "set_eq_preset",
    Command::SetBitPerfect(_) => "set_bit_perfect",
    Command::SetHeadroom(_) => "set_headroom",
    Command::SetFixedVolume(_) => "set_fixed_volume",
    Command::SetPeakGuard(_) => "set_peak_guard",
    Command::SetSacdArea(_) => "set_sacd_area",
    Command::SwitchOutput(_) => "switch_output",
}
