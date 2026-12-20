//! Untrusted `.wsz` skins: the archive, its bitmaps, PLEDIT.TXT, VISCOLOR.TXT and REGION.TXT,
//! loaded within the default limits, then every classic window drawn from the result and each
//! window shape turned into a mask. Nothing in a skin may panic, hang or exhaust memory.
#![no_main]

use dsdamp_skin::{Frame, Skin, eq_window, main_window, playlist_window, region};
use libfuzzer_sys::fuzz_target;
use std::sync::LazyLock;

static BASE: LazyLock<Skin> = LazyLock::new(Skin::default_skin);

fuzz_target!(|data: &[u8]| {
    let Ok(skin) = Skin::from_wsz(data, &BASE) else { return };
    let mut f = Frame::new(1, 1);
    for shade in [false, true] {
        main_window::draw(
            &mut f,
            &skin,
            &main_window::View { state: main_window::PlayState::Playing, elapsed: 61.0, shade, ..Default::default() },
        );
        eq_window::draw(&mut f, &skin, &eq_window::View { on: true, shade, ..Default::default() });
        let tracks = vec![playlist_window::Track { title: "1. Track".into(), length: "1:00".into() }];
        playlist_window::draw(
            &mut f,
            &skin,
            &playlist_window::View { width: 275, height: 116, tracks, current: Some(0), shade, ..Default::default() },
        );
    }
    for polys in skin.regions.values() {
        let _ = region::mask(polys, main_window::WIDTH, main_window::HEIGHT);
    }
});
