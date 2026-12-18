#!/bin/sh
# Builds the .deb for Debian and Ubuntu from a staged root.
#   MAINTAINER="Name <address>" packaging/deb/build.sh <root> <version> <out dir>
set -eu
root=$1
version=$2
out=$3
size=$(du -sk "$root/usr" "$root/etc" | awk '{s+=$1} END {print s}')
mkdir -p "$root/DEBIAN" "$out"
cat > "$root/DEBIAN/control" <<CONTROL
Package: nexshot
Version: $version
Architecture: amd64
Maintainer: ${MAINTAINER:?the maintainer, as Name <address>}
Installed-Size: $size
Depends: libc6 (>= 2.35), libxkbcommon0, tesseract-ocr, gstreamer1.0-tools, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-pipewire, gstreamer1.0-libav, fontconfig, xdg-utils, xdg-desktop-portal
Section: graphics
Priority: optional
Homepage: https://github.com/DerKezorm/nexshot
Description: region screenshots and recordings for Wayland
 Press a key, drag over an area or click a window, and copy, save or
 record it. Markup, text recognition, QR codes, videos with sound,
 scrolling captures and pinned images; sharp at every scale.
CONTROL
# Debian wants the licence beside the docs.
install -Dm644 "$root/usr/share/licenses/nexshot/LICENSE" "$root/usr/share/doc/nexshot/copyright"
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/nexshot_${version}_amd64.deb"
rm -r "$root/DEBIAN"
