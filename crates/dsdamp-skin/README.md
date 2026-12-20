# dsdamp-skin

Classic Winamp 2.x skins for [dsdamp](../../README.md): loading `.wsz` files and drawing the
classic windows (main, equalizer, playlist and the generic windows) pixel for pixel, with
hit-testing. No window system, no audio and no player state: a front end passes a view of the
state in and gets pixels and the control under the pointer back, so every window renders
headless in tests.

- **Untrusted skins.** `.wsz` files are zip archives from the internet. The crate reads them
  with its own small zip reader (`archive`): stored and deflated entries only, every offset
  checked, inflating stopped at a limit. `Limits` caps the file, its entries, each unpacked
  file, their total and every bitmap's size; only the files a skin uses are unpacked. A damaged
  part is skipped and listed in `Skin::problems`, and the built-in skin fills the gap. The
  `wsz_skin` fuzz target loads skins and draws every window from them.
- **Built-in skin.** Drawn from code at start-up (`default_skin`), so no binary skin is kept in
  the repository.
- **Text.** The crate carries no font. The program installs one (`font::install`, or
  `font::install_system` for Liberation Sans, Arial or DejaVu Sans); until then text draws
  nothing, which keeps the golden renders the same everywhere.
- **Golden renders.** `tests/golden.rs` draws every window in its main states from the built-in
  skin and from a skin loaded through the `.wsz` path and compares hashes with
  `tests/golden.txt`. `DSDAMP_SNAPSHOTS=<dir>` writes the PNGs, `DSDAMP_SNAPSHOT_SKINS=<dir>`
  also renders every `.wsz` in a folder (community skins are not committed), and
  `DSDAMP_BLESS=1` rewrites the hashes after an intended change.

## Licence

MIT only (not MIT OR Apache-2.0 like the other libraries): the crate is a fork of g-amp's
`gamp-skin` and `gamp-ui` crates and keeps their licence and notice ([NOTICE](NOTICE));
[LICENSE-MIT](LICENSE-MIT) is the repository's MIT text.
[PROVENANCE.md](../../PROVENANCE.md) records the source commit and what changed.
