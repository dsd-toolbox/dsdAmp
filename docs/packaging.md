# Packaging

The Fedora RPM and the `.deb` install both the skinned window (`dsdamp`, with its `.desktop`
entry, icon and AppStream metainfo) and the terminal program (`dsdamp-cli`, with its man page
and AppStream metainfo). The package name is `dsdamp`. `make flatpak` builds two bundles that
install side by side:

| App id | Binary | What it is |
|---|---|---|
| `org.dsdtoolbox.DsdAmp` | `dsdamp` | Graphical program (the classic skinned window) |
| `org.dsdtoolbox.DsdAmp.Tui` | `dsdamp-cli` | Terminal program (CLI and TUI) |

These recipes produce a Fedora source RPM, the two Flatpaks and a `.deb`. Tagged releases
create a draft GitHub Release (`v0.1.0-beta.1` is published). COPR, Flathub and an apt
repository are a later issue: they need accounts, and a Flathub build also needs an offline
list of Cargo sources. `.github/workflows/packaging.yml` only builds the packages, on x86_64,
with no secrets. Cargo is capped at 16 jobs.

The version is the workspace version in `Cargo.toml` (currently `0.1.0-beta.1`).

## Fedora RPM

The source RPM vendors the crates. The RPM build is offline and uses the distribution's
Rust, which must be 1.85 or newer, the same shape a later COPR build would use.
`.copr/Makefile` is the entry point COPR would call. No COPR project is set up.

On Fedora, install the build tools and build from a git checkout:

```sh
sudo dnf install cargo rust rpm-build gcc gcc-c++ make cmake pkgconf-pkg-config \
    alsa-lib-devel desktop-file-utils libappstream-glib git-core xz gzip
packaging/make-srpm.sh HEAD "$PWD/packaging/dist"
rpmbuild --define "_topdir $PWD/packaging/dist/rpm" \
    --rebuild packaging/dist/dsdamp-0.1.0.beta.1-1.src.rpm
```

`make-srpm.sh` takes a git commit. The binary RPM is under `packaging/dist/rpm/RPMS/`.
The filename uses the workspace version (RPM replaces `-` in pre-release suffixes with `.`).
Give `rpmbuild` an absolute top directory (`$PWD/...`); a relative one is not the checkout.

## Flatpak

`make flatpak` needs podman on the host and nothing else. It copies a clean tree into a
Fedora container (the same Fedora 44 digest the CI workflows pin) and runs flatpak-builder
there. The container installs flatpak, flatpak-builder and the public Flathub remote, so the
host is not assumed to have them. The container is privileged because flatpak-builder's
sandbox needs mounts a normal container cannot make. The bundles are
`out/flatpak/org.dsdtoolbox.DsdAmp.flatpak` and
`out/flatpak/org.dsdtoolbox.DsdAmp.Tui.flatpak`.

```sh
make flatpak
```

The manifests are `packaging/flatpak/org.dsdtoolbox.DsdAmp.yml` and
`packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.yml`. Both use
`org.freedesktop.Platform//26.08` and the `org.freedesktop.Sdk.Extension.rust-stable`
extension. Cargo fetches crates while each module builds. That network step is fine for
this recipe and for CI; a published Flathub build should vendor its sources instead.
Each module sets `no-debuginfo` and strips its binary in the SDK. flatpak-builder would
otherwise split debug info with `eu-strip` on the host, which a normal install does not
provide.

To try a bundle:

```sh
flatpak install --user out/flatpak/org.dsdtoolbox.DsdAmp.Tui.flatpak
flatpak run org.dsdtoolbox.DsdAmp.Tui --version
flatpak install --user out/flatpak/org.dsdtoolbox.DsdAmp.flatpak
flatpak run org.dsdtoolbox.DsdAmp
```

Finish arguments, and why each one is there:

| Argument | Bundles | Why |
|---|---|---|
| `--device=all` | both | Direct ALSA device nodes, including for native DSD. This is every device node, not only the sound devices. The packaging issue requires it. |
| `--device=dri` | GUI | The GPU node for the window. `--device=all` already includes it; the manifest names it so the reason is next to the window sockets. |
| `--socket=pulseaudio` | both | The default ALSA device reaches the host sound server (PulseAudio or PipeWire) |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | GUI | The window on Wayland, and on X11 when Wayland is not there |
| `--share=network` | both | Discovery, and network speakers fetching audio from this program. Discovery sends its own SSDP and mDNS packets, so a session bus name is not required. |
| `home`, `xdg-music`, `xdg-download`, `/run/media`, `/mnt` | both | Files the user names. `home` covers the usual music and downloads folders; the `xdg` paths cover those folders when they sit outside the home directory. Other paths need a local `flatpak override`. |
| `--own-name=org.freedesktop.ReserveDevice1.*` | both | Reservation names such as `org.freedesktop.ReserveDevice1.Audio0`. Owning the name includes talking to the current owner. |

## Debian package

`packaging/deb/build.sh` builds a binary `.deb`. It is not a source package for the Debian
archive. It needs Rust 1.85 or newer, `gcc`, `g++`, `cmake`, `make`, `pkg-config`, the
ALSA headers and `dpkg-deb`. Ubuntu 24.04's `rustc` package is older than 1.85; install
a newer Rust (for example with rustup) before the script.

```sh
packaging/deb/build.sh
```

The package is `packaging/dist/dsdamp_<version>-1_<arch>.deb`. When `dpkg-shlibdeps` can
see the ALSA library it sets the dependency; otherwise the package depends on
`libasound2t64` or `libasound2`.

## What CI checks

On a pull request that changes more than documentation, the packaging workflow:

1. builds the source RPM and the binary RPM in a Fedora container;
2. runs `make flatpak` on the runner (podman; flatpak-builder runs in the Fedora container) and checks both bundles;
3. builds the `.deb` on Ubuntu with Rust 1.100.

A failure of any of the three fails the workflow. The built files are kept as workflow
artifacts for 30 days (`dsdamp-linux-rpm`, `dsdamp-linux-deb`, `dsdamp-linux-flatpak`). On a
`v*` tag, `release.yml` attaches them to a draft GitHub Release.

## Releases

A version tag (`v0.1.0`, or `v0.1.0-beta.1` for a pre-release) runs
`.github/workflows/release.yml`:

1. the tag must equal `v` plus the workspace version in `Cargo.toml`, `changelog.d/` must hold
   no fragments, and `CHANGELOG.md` must have a section for the version (the release pull
   request bumps the version and runs `.github/scripts/changelog.py fold`);
2. the packaging workflow above and `windows-packaging.yml` build from the tagged commit;
3. a draft GitHub Release is created after renaming any `~` in package names to `.` (matching
   how GitHub stores release assets), listing each package to check that `dsdamp` and
   `dsdamp-cli` are present (`.github/scripts/check-release-assets.sh`), writing `SHA256SUMS`
   without its own entry, and attaching the version's CHANGELOG section as notes (marked as a
   pre-release when the version has a suffix). The draft is downloaded back and checked with
   `sha256sum -c SHA256SUMS`.

Nothing is published automatically: a maintainer checks the draft and publishes it. The
Windows files are unsigned. The MSI product version is the numeric part of the version,
because Windows Installer accepts numbers only.
