# Provenance

Where code, data and designs in this repository come from, and under which licence. Every
borrowed item gets a row before it lands (AGENTS.md, "Licence boundary").

| Item | Source | Licence | Used for |
|---|---|---|---|
| `.github/scripts/rust-setup.sh`, `.github/requirements/zizmor.txt` | dsd2pcm-rs (DSD Toolbox), copied unchanged | MIT OR Apache-2.0 | CI toolchain setup; zizmor pinned by hash |
| `.github/scripts/fuzz-smoke.sh` | dsd2pcm-rs (DSD Toolbox), copied with one comment line changed | MIT OR Apache-2.0 | Runs every fuzz target in CI |
| `.github/scripts/check.sh`, `.github/workflows/*.yml` | Follow dsd2pcm-rs's `check.sh` and workflows (DSD Toolbox), adapted | MIT OR Apache-2.0 | `make check` and CI |
| `LICENSE-MIT`, `LICENSE-APACHE`, `COPYING`, `LICENSES/CC-BY-4.0.txt` | Standard licence texts. The same bytes are copied into each crate: `LICENSE-MIT` and `LICENSE-APACHE` for MIT OR Apache-2.0, `COPYING` for GPL-3.0-or-later | — | Licences of the code and the documentation |

## Planned sources

Recorded now so the boundary is decided before the code arrives (docs/design.md):

| Item | Source | Licence | Milestone |
|---|---|---|---|
| `dsdamp-skin` | Fork of g-amp's `gamp-skin` and `gamp-ui` crates (https://github.com/gworkshopapps/g-amp). The crate stays MIT only (not MIT OR Apache-2.0) and keeps g-amp's copyright notice in its own licence file and in NOTICE | MIT | M6a |
| Skin parsing and layout behaviour (reference) | Webamp (https://github.com/captbaritone/webamp); any ported logic keeps its notice | MIT | M6a |
| NeoAmp (https://github.com/BlakeGardner/NeoAmp) | Behaviour reference only: no licence, so no code is taken | — | — |
| cliamp | TUI layout and keys, ideas only, no code | MIT | M4 |
| `dsdamp-asio` | Steinberg ASIO SDK. Since late 2025 the SDK is GPL-3.0-or-later or proprietary; dsdamp takes the GPL route, so `dsdamp-asio` and the programs that use it are GPL-3.0-or-later. Steinberg's terms for the ASIO name and logo are still to be checked | GPL-3.0-or-later | M6b |
