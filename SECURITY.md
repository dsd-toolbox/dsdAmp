# Security policy

dsdamp will read audio files, skins, playlists and network streams from untrusted sources and
drive audio hardware, so parser, memory-safety and real-time bugs are treated as security
issues. This page says which versions get fixes and how to report a problem privately.

## Supported versions

| Version | Security fixes |
|---|---|
| main (no release yet) | Yes |

The first release is 0.1 (after milestone M3). A fix is released as a new patch version; a
published version or tag is never changed.

## Scope

- The library crates (`dsdamp-sink`, `dsdamp-engine`, `dsdamp-control`, `dsdamp-net`, later
  `dsdamp-skin`) and the programs (`dsdamp`, `dsdamp-cli`, `dsdamp-quality`, `dsdamp-endpoint`).
- The control API, the endpoint protocol and, later, the control API's network transport.
- The release artefacts and the CI and release workflows under `.github/`.

Out of scope: bugs in dependencies that do not affect dsdamp (report those upstream).

## Reporting a vulnerability

Do not open a public issue. Report it privately through GitHub: the repository's
**Security** tab, **Report a vulnerability**
([direct link](https://github.com/dsd-toolbox/dsdamp/security/advisories/new)).

Please include the version or commit, the platform, the audio device and driver if one is
involved, what happens and what you expected, and a minimal input that reproduces it.

## What to expect

This is a small project. We aim to acknowledge a report within a week and to keep you
informed while it is investigated. A confirmed issue is fixed in a patch release and
published as a GitHub security advisory, with credit to you unless you prefer otherwise.
Please give us the chance to release a fix before you disclose the issue.

## How the project guards against issues

- Untrusted input is bounds-checked, size-limited and fuzzed; parsers never panic on bad input.
- `unsafe` code is confined to named files, each block with a safety note ([AGENTS.md](AGENTS.md)).
- cargo-deny checks the RustSec advisory database on every pull request and weekly; Dependabot
  proposes updates; CodeQL and zizmor scan the code and the workflows.

Part of the [DSD Toolbox](https://github.com/dsd-toolbox/dsd-toolbox).
