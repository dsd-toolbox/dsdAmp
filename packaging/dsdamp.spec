# Fedora source package for dsdamp and dsdamp-cli. packaging/make-srpm.sh fills
# in the version and date, vendors the crates, and writes the SRPM. rpmbuild is
# offline and uses the distribution's Rust (no cargo macros). COPR is not configured.

%global debug_package %{nil}
%global upstream_version @UPSTREAM@

Name:           dsdamp
Version:        @RPMVERSION@
Release:        1%{?dist}
Summary:        Play DSD and PCM files in a skinned window or from the terminal
License:        GPL-3.0-or-later
URL:            https://github.com/dsd-toolbox/dsdamp
Source0:        %{name}-%{upstream_version}.tar.gz
Source1:        %{name}-%{upstream_version}-vendor.tar.xz

ExclusiveArch:  x86_64 aarch64
BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  make
BuildRequires:  cmake
BuildRequires:  pkgconf-pkg-config
BuildRequires:  alsa-lib-devel
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib
Requires:       hicolor-icon-theme
# Wayland and X11 libraries are loaded at run time via dlopen.
Recommends:     libwayland-client
Recommends:     libxkbcommon
Recommends:     libX11
Recommends:     libxcb
Recommends:     libX11-xcb
Recommends:     libxkbcommon-x11

%description
dsdamp plays DSF, DFF, WAV and FLAC files through the system output or a
network speaker. It provides the skinned window (dsdamp) and the terminal
program (dsdamp-cli). DSD is converted to PCM for these outputs, and the
programs say so. This is a pre-release package.

%prep
%autosetup -n %{name}-%{upstream_version}
tar -xJf %{SOURCE1}
mkdir -p .cargo
cp packaging/cargo-offline.toml .cargo/config.toml

%build
unset CARGO_TARGET_DIR || true
export CARGO_TARGET_DIR="%{_builddir}/%{name}-%{upstream_version}/target"
export CARGO_NET_OFFLINE=true
jobs=$(nproc)
if [ "$jobs" -gt 16 ]; then jobs=16; fi
export CARGO_BUILD_JOBS=$jobs
nice -n 15 cargo build --release --offline --locked -p dsdamp-cli -p dsdamp
printf '%s\n' "$CARGO_TARGET_DIR" > .packaged-target-dir

%check
td=$(cat .packaged-target-dir)
"$td/release/dsdamp" --version | grep -qx "dsdamp %{upstream_version}"
"$td/release/dsdamp-cli" --version | grep -qx "dsdamp-cli %{upstream_version}"
desktop-file-validate packaging/flatpak/org.dsdtoolbox.DsdAmp.desktop
appstream-util validate-relax --nonet packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml
appstream-util validate-relax --nonet packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml

%install
td=$(cat .packaged-target-dir)
install -Dpm 0755 "$td/release/dsdamp" %{buildroot}%{_bindir}/dsdamp
install -Dpm 0755 "$td/release/dsdamp-cli" %{buildroot}%{_bindir}/dsdamp-cli
install -Dpm 0644 packaging/dsdamp-cli.1 %{buildroot}%{_mandir}/man1/dsdamp-cli.1
install -Dpm 0644 packaging/flatpak/org.dsdtoolbox.DsdAmp.desktop \
    %{buildroot}%{_datadir}/applications/org.dsdtoolbox.DsdAmp.desktop
install -Dpm 0644 packaging/flatpak/org.dsdtoolbox.DsdAmp.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/org.dsdtoolbox.DsdAmp.svg
install -Dpm 0644 packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml \
    %{buildroot}%{_metainfodir}/org.dsdtoolbox.DsdAmp.metainfo.xml
install -Dpm 0644 packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml \
    %{buildroot}%{_metainfodir}/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml

%files
%license COPYING
%doc README.md CHANGELOG.md
%{_bindir}/dsdamp
%{_bindir}/dsdamp-cli
%{_mandir}/man1/dsdamp-cli.1*
%{_datadir}/applications/org.dsdtoolbox.DsdAmp.desktop
%{_datadir}/icons/hicolor/scalable/apps/org.dsdtoolbox.DsdAmp.svg
%{_metainfodir}/org.dsdtoolbox.DsdAmp.metainfo.xml
%{_metainfodir}/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml

%changelog
* @DATE@ aclater <105859+aclater@users.noreply.github.com> - @RPMVERSION@-1
- dsdamp @UPSTREAM@ skinned window (dsdamp) and terminal program (dsdamp-cli). Not published.
