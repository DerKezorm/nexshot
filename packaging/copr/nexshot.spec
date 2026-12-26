# Built from the sources of a release, for Fedora COPR (copr.fedorainfracloud.org).
# The project needs "internet access during builds" on: cargo fetches the
# crates named in Cargo.lock.
# Release builds carry no debug info to split off.
%global debug_package %{nil}

Name:           nexshot
Version:        0.3.0
Release:        1%{?dist}
Summary:        Region screenshots and recordings for Wayland
License:        GPL-3.0-or-later
URL:            https://github.com/DerKezorm/nexshot
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz
ExclusiveArch:  x86_64

BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  gcc
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  python3

Requires:       fontconfig
Requires:       xdg-utils
Requires:       xdg-desktop-portal
# GStreamer by the elements nexshot uses.
Requires:       /usr/bin/gst-launch-1.0
Requires:       /usr/bin/gst-inspect-1.0
Requires:       gstreamer1(element-pipewiresrc)()(64bit)
Requires:       gstreamer1(element-videoconvert)()(64bit)
Requires:       gstreamer1(element-videocrop)()(64bit)
Requires:       gstreamer1(element-mp4mux)()(64bit)
Requires:       gstreamer1(element-h264parse)()(64bit)
# A software encoder that works on every machine; VA-API is used when present.
Requires:       (gstreamer1(element-x264enc)()(64bit) or gstreamer1(element-openh264enc)()(64bit))
Recommends:     (gstreamer1(element-fdkaacenc)()(64bit) or gstreamer1(element-avenc_aac)()(64bit))
Requires:       tesseract
Requires:       tesseract-langpack-eng
# Fedora's own libopenh264 is an empty stand-in; the working one comes from
# the Cisco repository, which Fedora Workstation has switched on.
Recommends:     openh264

%description
Press a key, drag over an area or click a window, and copy, save or record
it. Markup, text recognition, QR codes, videos with sound, scrolling
captures and pinned captures, sharp at every display scale.

%prep
%autosetup -n %{name}-%{version}

%build
# Every crate the lock file names, also those the licence list looks at.
cargo fetch --locked
cargo build --release --locked --offline
# The licence texts of the built-in libraries.
python3 packaging/third_party.py > THIRD-PARTY.md

%install
sh packaging/stage.sh target/release/nexshot %{buildroot}

%check
# The timing test is meant for development machines.
cargo test --release --locked -- --skip every_shape_draws_quickly

%files
%{_bindir}/nexshot
%{_datadir}/applications/io.github.derkezorm.nexshot.desktop
%config(noreplace) %{_sysconfdir}/xdg/autostart/io.github.derkezorm.nexshot.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.github.derkezorm.nexshot.svg
%{_datadir}/metainfo/io.github.derkezorm.nexshot.metainfo.xml
%license %{_datadir}/licenses/nexshot/LICENSE
%license %{_datadir}/licenses/nexshot/THIRD-PARTY.md
%doc %{_datadir}/doc/nexshot/README.md

%changelog
* Sat Dec 26 2026 DerKezorm - 0.3.0-1
- nextrans: pick one of the drawers that are there from a list, or name a new one

* Fri Dec 25 2026 DerKezorm - 0.2.0-1
- Light appearance: nexshot follows the light or dark colour scheme of the desktop

* Wed Dec 23 2026 DerKezorm - 0.1.1-1
- KDE Plasma: windows can be picked again while another KWin script is loaded

* Fri Dec 18 2026 DerKezorm - 0.1.0-1
- First release
