//! Whether the current owner of a playback device will release it.
//!
//! PipeWire holds `hw:` under `org.freedesktop.ReserveDevice1`. The bus name is decided
//! here. The call itself is not: there is no D-Bus client yet. A stand-in owner is enough
//! to test the decision, and the real call can implement [`DeviceOwner`] later.

use crate::error::{Error, Result};

/// What the current owner answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerReply {
    /// The owner released the device.
    Released,
    /// The owner refused, or did not answer in time.
    Refused,
}

/// The one question asked before an exclusive open.
pub trait DeviceOwner {
    /// Asks the owner of `name` to release it.
    fn request_release(&mut self, name: &str) -> std::result::Result<OwnerReply, String>;
}

/// The well-known bus name for ALSA card `card` (`Audio0` is card 0).
pub fn audio_name(card: u32) -> String {
    format!("org.freedesktop.ReserveDevice1.Audio{card}")
}

/// Asks `owner` to release card `card`. A refusal is an error and does not open anything:
/// this function has no device handle.
pub fn release_for_exclusive(card: u32, owner: &mut dyn DeviceOwner) -> Result<()> {
    let name = audio_name(card);
    match owner.request_release(&name) {
        Ok(OwnerReply::Released) => Ok(()),
        Ok(OwnerReply::Refused) => Err(Error::Device(format!("{name} did not release the device"))),
        Err(error) => Err(Error::Device(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Script {
        reply: std::result::Result<OwnerReply, String>,
        seen: Option<String>,
    }

    impl DeviceOwner for Script {
        fn request_release(&mut self, name: &str) -> std::result::Result<OwnerReply, String> {
            self.seen = Some(name.to_owned());
            self.reply.clone()
        }
    }

    #[test]
    fn the_bus_name_is_the_card_index() {
        assert_eq!(audio_name(0), "org.freedesktop.ReserveDevice1.Audio0");
        assert_eq!(audio_name(2), "org.freedesktop.ReserveDevice1.Audio2");
    }

    #[test]
    fn a_release_is_the_only_success() {
        let mut owner = Script { reply: Ok(OwnerReply::Released), seen: None };
        release_for_exclusive(1, &mut owner).unwrap();
        assert_eq!(owner.seen.as_deref(), Some("org.freedesktop.ReserveDevice1.Audio1"));

        let mut busy = Script { reply: Ok(OwnerReply::Refused), seen: None };
        let err = release_for_exclusive(1, &mut busy).unwrap_err();
        assert!(err.to_string().contains("did not release"));

        let mut down = Script { reply: Err("no session bus".to_owned()), seen: None };
        let err = release_for_exclusive(0, &mut down).unwrap_err();
        assert!(err.to_string().contains("no session bus"));
    }
}
