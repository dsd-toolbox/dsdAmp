# Windows packaging

This page is the Windows section of the packaging notes. `docs/packaging.md`
is not on the default branch yet: the open Linux packaging pull request adds
it. When that file lands, this section should move into it.

Windows 11 is a first-class platform. These packages contain both the skinned
window (`dsdamp.exe`) and the terminal program (`dsdamp-cli.exe`). Nothing here
is signed. Every file name ends in `-unsigned` until signing exists.

## What is built

`.github/workflows/windows-packaging.yml` runs on `windows-latest` and uploads
one artifact, `dsdamp-x86_64-windows-unsigned`, kept for 30 days:

| File | What it is |
|---|---|
| `dsdamp-<id>-x86_64-windows-unsigned.msi` | Per-user installer with a Start menu shortcut for `dsdamp.exe` |
| `dsdamp-<id>-x86_64-windows-unsigned.zip` | Portable zip of the same programs |
| `SHA256SUMS` | SHA-256 of those two files, GNU format (`hash` then two spaces then the name) |

`<id>` is the tag version on a push of `vMAJOR.MINOR.PATCH`, and that version
must match `Cargo.toml`. The job fails on any other tag shape, and it fails
when the tag and `Cargo.toml` disagree. A nightly run and a manual run use
`<Cargo.toml version>-g<the first 12 hex characters of the commit>`, for example
`0.0.0-g0123456789ab`. The current version is `0.0.0`.

The MSI product version is not `0.0.0`. Windows Installer does not upgrade a
`0.0.0` product reliably, so while `Cargo.toml` is `0.0.0` the product version
is `0.0.1`, and a tag `v0.0.0` fails. From `0.0.1` upward the product version
matches `Cargo.toml`. A later build of the same product version replaces the
installed copy. `SOURCE.txt` records the commit.

The job runs nightly (02:11 UTC), on those tags, and when started by hand
(`workflow_dispatch`). It does not run on pull requests. It does not publish a
GitHub release. `contents` is read-only.

## Installer

The MSI is built with WiX 4.0.5 (`wix build` on `packaging/windows/dsdamp.wxs`),
the same WiX command [sacdfs](https://github.com/dsd-toolbox/sacdfs) uses. WiX 6
and later binary releases add an Open Source Maintenance Fee EULA, so this
stays on 4.0.5. That tool needs the .NET 6 runtime, which the job installs.
4.0.5 is the pin, not the newest WiX.

The installer is per-user. It does not ask for an administrator. It puts the
files in `%LOCALAPPDATA%\dsdamp`, adds that directory to the user `PATH`, and
creates a Start menu shortcut for `dsdamp.exe`:

- `dsdamp.exe`
- `dsdamp-cli.exe`
- `COPYING` (GPL-3.0-or-later)
- `NOTICE`
- `SOURCE.txt` (repository URL, git commit, and a line that the build is unsigned)

There is no installer UI, so a quiet install works:

```text
msiexec /i dsdamp-0.0.0-g0123456789ab-x86_64-windows-unsigned.msi /qn
msiexec /x dsdamp-0.0.0-g0123456789ab-x86_64-windows-unsigned.msi /qn
```

The commands after install are `dsdamp` and `dsdamp-cli`. A rebuild of the same
product version replaces the installed copy.

## Portable zip

The zip is the same five files. Unzip it and run `dsdamp.exe` or `dsdamp-cli.exe`.
It does not install anything and it does not change `PATH`.

## Winget

`packaging/winget/` is a manifest template for `DsdToolbox.DsdAmp` (installer
type `wix`, x64, user scope). The URL and the SHA-256 are placeholders.
The template is not submitted. Submission waits until a signed release exists;
the file name then drops `-unsigned`.

## Signing

Signing is not part of this job. When a signing path exists, drop `-unsigned`
from the file names and point the winget template at that signed MSI.
