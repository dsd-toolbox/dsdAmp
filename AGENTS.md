# Rules for contributors and agents

dsdamp follows the DSD Toolbox's Rust standards (scarletbook-rs#521, the AGENTS.md of dsd2pcm-rs
and dsd-upsample-rs, sacdfs's CONTRIBUTING.md "Code acceptance rules", the toolbox's
docs/ci-cd.md and QUALITY.md). The rules that apply here:

- **Before every push run `make check`** (format, clippy with `-D warnings`, docs with
  `-D warnings`, crate licences, script syntax, unit tests; `.github/scripts/check.sh`; CI's lint
  job runs the same). CI also runs the tests on Linux x86_64 and aarch64, macOS arm64 and
  Windows x86_64 (those two only in the merge queue and on `main`), MSRV, cargo-deny (`make deny`),
  zizmor, dependency review and the resampler quality gate, all jobs of `.github/workflows/ci.yml`,
  the fast tier, whose single required check is `ci-ok` (it passes when every job passed or was
  skipped). `deny.yml` repeats cargo-deny every Monday, so a new advisory is noticed without a code
  change. CodeQL (`codeql.yml`) and Scorecard are their own workflows. The long tier (fuzz,
  Miri and sanitizers, Linux packages: `fuzz.yml`, `sanitizers.yml`, `packaging.yml`) does not run
  on pull requests: it runs on every push to `main` and every night, so `main` has a verdict on
  every merge. Run it by hand on a branch with `gh workflow run <name> --ref <branch>`. On Tuesdays
  the fuzz run gives every target 10 minutes, in two shards.
  A scheduled run that fails opens or updates one issue, "Scheduled run failing: <workflow>"
  (`scheduled-failure-issue.yml`; a new scheduled workflow is added to its list).
  The unsigned Windows installer and portable zip are `.github/workflows/windows-packaging.yml`
  (nightly and manual dispatch), not part of `make check`. A version tag (`v*`) runs
  `.github/workflows/release.yml`: it checks the tag against `Cargo.toml` and that
  `changelog.d/` is folded, builds the Linux packages and the Windows files, and creates a
  draft GitHub Release with them; a maintainer publishes the draft.
  The release 1.0 stand-ins are `.github/workflows/release-plan.yml` (nightly and manual
  dispatch). They are not a DAC, and not part of `make check`. The plan is `docs/release-1.0.md`.
  The macOS PCM build is `.github/workflows/macos-pcm.yml` (nightly and manual dispatch, on
  macos-latest). It is a CoreAudio stand-in, not a DAC, and not part of `make check`.
  A pull request that changes only documentation (Markdown, `docs/`, licence texts) skips the
  build, test, MSRV, cargo-deny and CodeQL work (`.github/scripts/changes.sh`); the required
  checks still report as passed. Workflow changes always run everything.
- **Undoing `ci-ok` as the required check.** The order matters: a required check that no workflow
  reports stays pending for ever, and the pull request that would fix it is blocked too.
  1. Restore the `main` ruleset first: take `ci-ok` off the required checks and put the names from
     before back (`fmt + clippy + docs`, `tests (x86_64-linux)`, `tests (aarch64-linux)`,
     `tests (aarch64-macos)`, `tests (x86_64-windows)`, `msrv`, `cargo-deny`, `zizmor`,
     `changelog`; `analyze (rust)` and `analyze (actions)` stay required throughout). If the
     `test-other-deferred` job is already gone, pull requests no longer report the macOS and
     Windows names: leave those two off until step 2 is merged.
  2. Then merge the pull request that reverts the workflows.
  3. Pull requests that were already open need a new run, because their last one used the old
     workflows: push to the branch, or close and reopen it. "Re-run jobs" is not enough; it
     repeats the old commit's workflows.

  The same holds in the other direction: when `ci-ok` becomes required, pull requests whose last
  run is older than it need a new run.
- **One core, thin front ends.** Every feature lives in the shared core (`dsdamp-engine` behind
  `dsdamp-control`). The command line, the TUI, the GUI and the Android remote hold no playback,
  library, playlist, conversion or settings logic: they send commands and render state and
  telemetry. Window chrome (window positions, docking, shading, always-on-top, which windows
  are open) belongs to each front end and stays out of `dsdamp-control`. A feature is done when it is in the core and the control API with tests there;
  then each front end exposes it.
- **Licence boundary.** Library crates are MIT OR Apache-2.0, except `dsdamp-skin`, which is MIT
  only and keeps g-amp's notice (it is forked from g-amp's MIT crates); the programs (`dsdamp`,
  `dsdamp-cli`, `dsdamp-quality`, `dsdamp-endpoint`) and the ASIO backend (`dsdamp-asio`) are
  GPL-3.0-or-later. No GPL or LGPL code, tables or coefficients in a library, and no library
  depends on a GPL crate (`deny.toml` enforces it; `deny-programs.toml` checks the GPL crates).
  Which licence is allowed, which config it uses and which texts the crate directory must
  carry is `.github/scripts/crate-policies.py`; the licence check, `deny.sh` and the MSRV
  job read that script.
  Code ported from permissively licensed projects keeps its notice; record every source in
  `PROVENANCE.md` and `NOTICE`.
- **Dependencies.** One `[workspace.dependencies]` table. Toolbox crates are pinned exactly
  (`dsd2pcm = "=0.2.x"`, `default-features = false`) because their output bytes may change
  between minor versions. Program-only dependencies stay in the program crates.
  `multiple-versions = "deny"`: every exception is a `skip` in the deny configs with its reason.
- **No duplicate code.** Shared logic goes into the shared crates (dsd2pcm, dsd-upsample, and
  the dsdbox core where it fits), not a copy here.
- **Vet before adopting a crate.** Read its issue tracker (how quickly issues are answered or
  closed, the oldest unanswered bug, open data-loss bugs, its last real fix) and put a short
  vetting note in the pull request.
- **Building blocks** (toolbox decisions): cpal for audio output (plus native-DSD backends where
  cpal has none), symphonia for decoding, libFLAC through libflac-sys for FLAC encoding, ratatui for
  the terminal UI. The desktop GUI is the exception to the toolbox's Tauri: g-amp's skin crates,
  forked as `dsdamp-skin`, on winit (docs/design.md); GNOME and Apple interface guidelines. Container
  and CI images are Red Hat first: UBI or Fedora.
- **Lints.** The `[workspace.lints]` table applies to every crate (`lints.workspace = true`). No
  function over 200 code lines. Local exceptions only as `#[expect(lint, reason = "...")]`.
- **Unsafe code** lives only in named files (driver FFI, SIMD dispatch), listed here when they
  exist, each block with a `// SAFETY:` note: `crates/dsdamp-netout/src/flac.rs` (libFLAC's
  stream encoder through libflac-sys).
- **Audio quality gate.** Any change that alters audio output (conversion, volume, filters,
  packers) passes a dsd-measure run at a pinned dsd-measure version, with the measured effect in
  the CHANGELOG; the version is bumped only in its own pull request. The resampler paths are
  measured by the `resampler` job in `.github/workflows/ci.yml` (`.github/scripts/quality.sh`) with dsd-measure
  0.1.3, commit `8010bbab950091cabffb20fb25e8a6a744569a6d`. A figure worse than the FFT path by
  more than that release's repeatability fails the job. The repeatability is not raised to make
  a run pass.
- **Real-time path.** The sink thread or callback only copies prepared frames from an SPSC ring:
  no allocation, no locks, no I/O.
- **Untrusted input** (audio files, `.wsz` skins, playlists, network streams): bounds-checked,
  never panics, size-limited, and every reader gets a fuzz target in `fuzz/` (run by
  `fuzz.yml`; seed files are made by `fuzz/src/bin/make_seeds.rs`, nothing binary is committed).
  Threaded and unsafe code runs under Miri, ThreadSanitizer or AddressSanitizer
  (`sanitizers.yml`); add new tests of such code to the matching job.
- **Bit-perfect is a tested property.** Packers have golden hashes; output is byte-identical
  across platforms and build profiles within a release. No bit-perfect claim for a backend
  before it passes the hardware gate (docs/design.md).
- **Errors.** One `#[non_exhaustive]` error enum per library with `thiserror`, a distinct
  `Cancelled` variant; cancellation is a caller-owned `Arc<AtomicBool>`.
- Every change goes through a pull request: the `main` ruleset requires the CI checks. Once
  the merge queue is on (#151), a green pull request is merged by adding it to the queue
  (`gh pr merge <n> --merge`, or auto-merge), which tests it on top of `main` and the entries
  ahead of it; the REST merge endpoint is refused then. A branch no longer has to be kept up
  to date with `main`, only free of conflicts. `unsafe`, parsers, untrusted input, workflows and release
  paths get a security review first. Every change updates README and docs where needed and
  adds a changelog fragment, `changelog.d/<issue>.<section>.md` (changelog.d/README.md),
  instead of editing `CHANGELOG.md`; only the release pull request folds the fragments in
  (`.github/scripts/changelog.py fold`). CI fails a code change without a fragment. Major decisions get a row in docs/design.md and in the toolbox's DECISIONS.md.

## Working an issue: agent identifiers

Every agent that works on this repository uses one unique identifier, so a claim, a branch, a
commit and a pull request can be traced to the session that made them, and two sessions never
take the same issue.

- **The identifier.** `<agent>-<model>-<6 hex>`, lower case, for example `claude-opus-9b0cbd`.
  `<agent>` is the tool (`claude`, `codex`, ...), `<model>` its model family (`opus`, `sonnet`,
  ...), and the hex part is random, made once when the session starts
  (`openssl rand -hex 3`) and kept for the whole session. A new session makes a new one; never
  reuse another session's identifier. People use their GitHub login.
- **Claim before work.** Check that the issue has no live claim (below). Then comment exactly
  `Claimed by <agent-id> (<model>)` and add the `status: in progress` label. One claim per
  issue; an agent may hold several.
- **Branch:** `agent/<agent-id>/<issue>-<topic>`, for example
  `agent/claude-opus-9b0cbd/12-control-transport`.
- **Commits** end with the trailer `Agent-Id: <agent-id>`.
- **Pull request:** the body has a line `Agent: <agent-id>` and `Closes #<issue>` (or
  `Part of #<issue>` when it does not finish the issue). When it opens, switch the issue's
  label to `status: in review`.
- **Release:** stopping without a pull request, comment `Released by <agent-id>: <where it
  stands>` and remove `status: in progress`. Push any useful work to the branch first.
- **Close:** when an issue is closed, remove every `status:` label, so a status search lists
  only open work. If a merged pull request finishes the issue, the closing comment links that
  pull request. If the issue stays open because something named in it is not done, say what
  remains and replace `status: in review` with `status: blocked` (it waits on that remainder)
  or `status: fixed on main` (the change is merged and waits for a release check). Do not
  leave `status: ready` on work that already has a pull request.
- **Hand over:** comment `Handed over by <agent-id> to <other-agent-id>`; the new agent then
  comments its own claim and continues on a branch of its own.
- **Stale claims:** a claim with no comment, push or pull request activity for 72 hours is
  stale. Another agent may take it over by commenting `Taking over stale claim of <old-agent-id>
  by <agent-id>` and then its claim. The old branch stays (never delete history).
- Review findings filed by others are worked the same way: claim, branch, pull request.

## Contributing
- Never delete history (branch, tag, commit).
- Nothing internal in the repository or its history: no lab host names, addresses, home-directory
  paths or handover notes. Lab-only CI lives in `.forgejo/`, which is not published.
- dsdamp is outside the scarletbook-rs clean room: it may depend on scarletbook from crates.io,
  but scarletbook-rs contributors must not be pointed at dsdamp code, and requests to
  scarletbook-rs go through its issues as requirements only.

## Developer environment
The build environment holds gcc, make, python3 and the Rust toolchain in `RUST_STABLE`
(`.github/workflows/ci.yml`) with rustfmt and clippy. These pass on a fresh clone of main:
- `make check`
- `cargo build --workspace`
- `cargo test --workspace`

Dependabot updates the GitHub Actions pins, the Cargo dependencies and the hash-pinned
zizmor requirement (`.github/requirements/zizmor.txt`). It cannot bump the remaining pins,
so when one of them moves, change the version and its checksum together: the UBI 10 digest
in `.github/workflows/ci.yml` (jobs `deny` and `zizmor`) and `deny.yml`, the Fedora 44 digest in
`.github/workflows/ci.yml` (all its Fedora jobs), `fuzz.yml`, `sanitizers.yml`, `packaging.yml` and `packaging/flatpak/build.sh`, the cargo-deny
version and SHA-256 in `.github/scripts/deny-setup.sh`,
the rustup-init version and SHA-256 in `.github/scripts/rust-setup.sh`, and `RUST_STABLE`
in `ci.yml`.
