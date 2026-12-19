# Packaging

The packages install the terminal program, `dsdamp-cli`. The graphical program is still a
placeholder and is not packaged. The package name is `dsdamp`; the command is `dsdamp-cli`,
so that name stays free for the graphical program.

These recipes produce a Fedora source RPM, a Flatpak and a `.deb`. Nothing is published.
COPR, Flathub and an apt repository are a later issue: they need accounts, and a Flathub
build also needs an offline list of Cargo sources. `.github/workflows/packaging.yml` only
builds the three packages, on x86_64, with no secrets. Cargo is capped at 16 jobs.

The version is the workspace version in `Cargo.toml` (0.0.0 until the first release).

## Fedora RPM

The source RPM vendors the crates. The RPM build is offline and uses the distribution's
Rust, which must be 1.85 or newer, the same shape a later COPR build would use.
`.copr/Makefile` is the entry point COPR would call. No COPR project is set up.

On Fedora, install the build tools and build from a git checkout:

```sh
sudo dnf install cargo rust rpm-build gcc gcc-c++ make cmake pkgconf-pkg-config \
    alsa-lib-devel libappstream-glib git-core xz gzip
packaging/make-srpm.sh HEAD "$PWD/packaging/dist"
rpmbuild --define "_topdir $PWD/packaging/dist/rpm" \
    --rebuild packaging/dist/dsdamp-0.0.0-1.src.rpm
```

`make-srpm.sh` takes a git commit. The binary RPM is under `packaging/dist/rpm/RPMS/`.
The filename uses the workspace version; the example above is version 0.0.0.
Give `rpmbuild` an absolute top directory (`$PWD/...`); a relative one is not the checkout.

## Flatpak

The manifest is `packaging/flatpak/org.dsdtoolbox.DsdAmp.yml`. It uses
`org.freedesktop.Platform//26.08` and the `org.freedesktop.Sdk.Extension.rust-stable`
extension. Cargo fetches crates while the module builds. That network step is fine for
this recipe and for CI; a published Flathub build should vendor its sources instead.

Install `flatpak` and `flatpak-builder`, and add the public Flathub remote if you have
not already. Then:

```sh
packaging/flatpak/build.sh
```

The bundle is `packaging/dist/org.dsdtoolbox.DsdAmp.flatpak`. The module sets
`no-debuginfo` and strips `dsdamp-cli` in the build. flatpak-builder would
otherwise split debug info with `eu-strip` on the host, which a normal install
does not provide. To try the bundle:

```sh
flatpak install --user packaging/dist/org.dsdtoolbox.DsdAmp.flatpak
flatpak run org.dsdtoolbox.DsdAmp --version
```

Finish arguments:

| Argument | Why |
|---|---|
| `--device=all` | Direct ALSA device nodes |
| `--socket=pulseaudio` | The default ALSA device reaches the host sound server (PulseAudio or PipeWire) |
| `--share=network` | Discovery, and network speakers fetching audio from this program |
| `home`, `xdg-music`, `xdg-download`, `/run/media`, `/mnt` | Files the user names. Other paths need a local `flatpak override` |
| `--own-name=org.freedesktop.ReserveDevice1.*` | Reservation names such as `org.freedesktop.ReserveDevice1.Audio0`. Owning the name includes talking to the current owner |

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
2. builds the Flatpak bundle;
3. builds the `.deb` on Ubuntu with Rust 1.100.

A failure of any of the three fails the workflow. The built files are not uploaded and
not published.
