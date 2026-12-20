# Provenance

Where code, data and designs in this repository come from, and under which licence. Every
borrowed item gets a row before it lands (AGENTS.md, "Licence boundary").

| Item | Source | Licence | Used for |
|---|---|---|---|
| `.github/scripts/rust-setup.sh`, `.github/requirements/zizmor.txt` | dsd2pcm-rs (DSD Toolbox), copied unchanged | MIT OR Apache-2.0 | CI toolchain setup; zizmor pinned by hash |
| `.github/scripts/fuzz-smoke.sh` | dsd2pcm-rs (DSD Toolbox), copied with one comment line changed | MIT OR Apache-2.0 | Runs every fuzz target in CI |
| `.github/scripts/check.sh`, `.github/workflows/*.yml` | Follow dsd2pcm-rs's `check.sh` and workflows (DSD Toolbox), adapted | MIT OR Apache-2.0 | `make check` and CI |
| `LICENSE-MIT`, `LICENSE-APACHE`, `COPYING`, `LICENSES/CC-BY-4.0.txt` | Standard licence texts. The same bytes are copied into each crate: `LICENSE-MIT` and `LICENSE-APACHE` for MIT OR Apache-2.0, `COPYING` for GPL-3.0-or-later | — | Licences of the code and the documentation |
| `crates/dsdamp-skin/` (`src/skin.rs`, `region.rs`, `frame.rs`, `font.rs`, `lang.rs`, `menu.rs`, `vis.rs`, the `*_window.rs` files, `lang/*.tsv`) | g-amp (https://github.com/gworkshopapps/g-amp), crates `gamp-skin` and `gamp-ui` at commit `2b17d3b2425542f46b0a2020bdf66006e57b15f8` (19 December 2026). Changed: `.wsz` loading bounded by `Limits` and read with the crate's own zip reader (`archive.rs`, new) instead of the `zip` crate; a damaged sheet is reported in `Skin::problems`, not logged; `thiserror` error type instead of `anyhow`; no bundled fonts (`font.rs` draws with `skrifa` and `ab_glyph_rasterizer` from a font the program installs); REGION.TXT point counts bounded; the app-update button removed; lints and docs brought to this repository's rules | MIT, Copyright (c) 2026 Fill in the Blank, LLC; notice kept in `crates/dsdamp-skin/NOTICE` | M6a: skins, drawing and hit-testing |
| `crates/dsdamp-skin/src/default_skin/` | g-amp's `tools/skin-gen` at the same commit, which draws its default skin "GAMP Classic". Changed: draws the sheets in memory at start-up instead of writing a `.wsz` file; titles and logo say DSDAMP | MIT, as above | The built-in skin |
| `crates/dsdamp-skin/src/sprites.json` | Webamp's sprite table (https://github.com/captbaritone/webamp), as carried by g-amp at the same commit, unchanged | MIT, Copyright (c) Jordan Eldredge | Sprite rectangles of the Winamp 2 skin format |
| `crates/dsdamp/assets/LiberationSans-Regular.ttf`, `crates/dsdamp/assets/LiberationSans-Bold.ttf`, `LICENSES/OFL-1.1-LiberationSans.txt` | Liberation Sans (https://github.com/liberationfonts/liberation-fonts), unmodified | SIL Open Font License 1.1 (`LICENSES/OFL-1.1-LiberationSans.txt`), Copyright (c) 2010 Google Corporation (RFN Arimo, Tinos, Cousine); Copyright (c) 2012 Red Hat, Inc. (RFN Liberation) | Bundled default playlist font in `dsdamp` |

## Planned sources

Recorded now so the boundary is decided before the code arrives (docs/design.md):

| Item | Source | Licence | Milestone |
|---|---|---|---|
| NeoAmp (https://github.com/BlakeGardner/NeoAmp) | Behaviour reference only: no licence, so no code is taken | — | — |
| cliamp | TUI layout and keys, ideas only, no code | MIT | M4 |
| `dsdamp-asio` | Steinberg ASIO SDK. Since late 2025 the SDK is GPL-3.0-or-later or proprietary; dsdamp takes the GPL route, so `dsdamp-asio` and the programs that use it are GPL-3.0-or-later. Steinberg's terms for the ASIO name and logo are still to be checked | GPL-3.0-or-later | M6b |
| `spikes/s1/s1-asio` | `ndsd-asio-sys` 0.2.5 (Apache-2.0). Its build downloads the Steinberg ASIO SDK. Not a member of the root workspace | Apache-2.0 crate; SDK GPL-3.0-or-later | S1 spike only |
| FlexASIO 1.10b and Scream 4.0 | Installed by `.github/scripts/flexasio-sim.sh` on the Windows runner. Not compiled into dsdAmp. FlexASIO is the software ASIO driver; Scream is the virtual render endpoint | FlexASIO MIT; Scream MS-PL | Simulated Windows output (`docs/windows-sim.md`). A real DAC is issue #7 |
