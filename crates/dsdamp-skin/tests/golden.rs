//! Golden renders: every classic window, in its main states, drawn headless from the built-in
//! skin and from a skin loaded through the `.wsz` path, compared by hash with
//! `tests/golden.txt`. No font is installed here (a separate test binary from the unit
//! tests), so text-free pixels are the same on every machine.
//!
//! - `DSDAMP_BLESS=1` rewrites `tests/golden.txt` after an intended change; review the PNGs.
//! - `DSDAMP_SNAPSHOTS=<dir>` writes each render as a PNG there.
//! - `DSDAMP_SNAPSHOT_SKINS=<dir of .wsz>` also renders every skin in that folder (community
//!   skins are not committed: their licences vary). Those renders are written, not compared.

#![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::collections::BTreeMap;

use dsdamp_skin::{Frame, Skin, eq_window, main_window, playlist_window};

/// FNV-1a over the frame's size and pixels: stable across platforms and Rust versions.
fn hash(f: &Frame) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    for v in [f.width, f.height].into_iter().chain(f.pixels.iter().copied()) {
        v.to_le_bytes().into_iter().for_each(&mut eat);
    }
    format!("{h:016x}")
}

fn main_views() -> Vec<(&'static str, main_window::View)> {
    let mut analyzer = dsdamp_skin::vis::Analyzer::default();
    analyzer.update(&[
        0.2, 0.5, 0.9, 0.7, 0.4, 0.3, 0.6, 0.8, 0.5, 0.2, 0.1, 0.3, 0.5, 0.7, 0.6, 0.4, 0.2, 0.1, 0.05,
    ]);
    let playing = main_window::View {
        state: main_window::PlayState::Playing,
        elapsed: 83.0,
        duration: Some(200.0),
        kbps: Some(5645),
        khz: Some(176),
        stereo: Some(true),
        volume: 0.75,
        balance: -0.25,
        shuffle: true,
        eq_open: true,
        playlist_open: true,
        focused: true,
        analyzer,
        ..Default::default()
    };
    vec![
        ("main-stopped", main_window::View::default()),
        ("main-playing", playing.clone()),
        (
            "main-paused",
            main_window::View { state: main_window::PlayState::Paused, blink_on: true, ..playing.clone() },
        ),
        ("main-hours", main_window::View { elapsed: 5000.0, duration: Some(12470.0), ..playing.clone() }),
        ("main-shade", main_window::View { shade: true, ..playing }),
    ]
}

fn eq_views() -> Vec<(&'static str, eq_window::View)> {
    let on = eq_window::View {
        on: true,
        preamp: -3.0,
        bands: [6.0, 4.0, 2.0, 0.0, -2.0, -4.0, -2.0, 0.0, 3.0, 12.0],
        focused: true,
        ..Default::default()
    };
    vec![
        ("eq-off", eq_window::View::default()),
        ("eq-on", on.clone()),
        ("eq-shade", eq_window::View { shade: true, volume: 0.5, ..on }),
    ]
}

fn playlist_views() -> Vec<(&'static str, playlist_window::View)> {
    let tracks: Vec<playlist_window::Track> = (1..=12)
        .map(|i| playlist_window::Track {
            title: format!("{i}. Track {i}"),
            length: format!("{}:{:02}", i, i * 4),
        })
        .collect();
    let open = playlist_window::View {
        width: 275,
        height: 232,
        tracks,
        current: Some(2),
        selected: [4, 5].into_iter().collect(),
        focused: true,
        ..Default::default()
    };
    vec![
        ("playlist", open.clone()),
        ("playlist-wide", playlist_window::View { width: 400, height: 290, ..open.clone() }),
        ("playlist-shade", playlist_window::View { shade: true, ..open }),
    ]
}

fn render_all(skin: &Skin, prefix: &str, out: &mut BTreeMap<String, Frame>) {
    for (name, v) in main_views() {
        let mut f = Frame::new(1, 1);
        main_window::draw(&mut f, skin, &v);
        out.insert(format!("{prefix}{name}"), f);
    }
    for (name, v) in eq_views() {
        let mut f = Frame::new(1, 1);
        eq_window::draw(&mut f, skin, &v);
        out.insert(format!("{prefix}{name}"), f);
    }
    for (name, v) in playlist_views() {
        let mut f = Frame::new(1, 1);
        playlist_window::draw(&mut f, skin, &v);
        out.insert(format!("{prefix}{name}"), f);
    }
}

/// A skin made the way skins are shipped: the built-in sheets with their colours inverted,
/// saved as BMP in a nested folder with upper-case names, plus text files and a window shape.
fn wsz_skin(base: &Skin) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (sheet, file) in dsdamp_skin::skin::SHEETS {
        if *sheet == "NUMS_EX" {
            continue;
        }
        let mut img = base.sheet(sheet).unwrap().clone();
        img.pixels_mut().for_each(|p| {
            p.0[0] = 255 - p.0[0];
            p.0[1] = 255 - p.0[1];
        });
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).to_rgb8().write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        files.push((format!("Inverted/{}.BMP", file.to_uppercase()), bmp.into_inner()));
    }
    let pledit = "[Text]\r\nNormal=#FFFF00\r\nCurrent=#FF00FF\r\nNormalBG=#101040\r\nSelectedBG=#404010\r\n";
    let region =
        "[Normal]\r\nNumPoints=8\r\nPointList=2,0, 273,0, 275,2, 275,114, 273,116, 2,116, 0,114, 0,2\r\n";
    files.push(("Inverted/PLEDIT.TXT".into(), pledit.into()));
    files.push(("Inverted/REGION.TXT".into(), region.into()));
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    dsdamp_skin::archive::write_stored(&refs)
}

#[test]
fn golden_renders() {
    let base = Skin::default_skin();
    let mut frames = BTreeMap::new();
    render_all(&base, "base/", &mut frames);
    let inverted = Skin::from_wsz(&wsz_skin(&base), &base).unwrap();
    assert!(inverted.problems.is_empty(), "{:?}", inverted.problems);
    assert_eq!(inverted.regions["normal"].len(), 1);
    render_all(&inverted, "inverted/", &mut frames);

    if let Ok(dir) = std::env::var("DSDAMP_SNAPSHOTS") {
        for (name, f) in &frames {
            let path = std::path::Path::new(&dir).join(format!("{}.png", name.replace('/', "-")));
            f.to_image().save(path).unwrap();
        }
        for e in std::env::var("DSDAMP_SNAPSHOT_SKINS")
            .into_iter()
            .flat_map(|d| std::fs::read_dir(d).unwrap())
            .flatten()
        {
            let Ok(skin) = Skin::from_wsz(&std::fs::read(e.path()).unwrap(), &base) else { continue };
            let mut other = BTreeMap::new();
            render_all(&skin, "", &mut other);
            for (name, f) in other {
                let file = format!("skin-{}-{name}.png", e.file_name().to_string_lossy());
                f.to_image().save(std::path::Path::new(&dir).join(file)).unwrap();
            }
        }
    }

    let got: String = frames.iter().map(|(name, f)| format!("{name} {}\n", hash(f))).collect();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden.txt");
    if std::env::var_os("DSDAMP_BLESS").is_some() {
        std::fs::write(path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path).unwrap_or_default().replace("\r\n", "\n");
    assert_eq!(
        got, want,
        "renders changed: check them with DSDAMP_SNAPSHOTS, then bless with DSDAMP_BLESS=1"
    );
}
