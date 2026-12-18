#!/bin/sh
# Lays out nexshot's files under a root for a package, as /usr would hold them.
#   packaging/stage.sh <nexshot binary> <root>
set -eu
bin=$1
root=$2
here=$(cd "$(dirname "$0")/.." && pwd)
id=io.github.derkezorm.nexshot

install -Dm755 "$bin" "$root/usr/bin/nexshot"
# KWin hands screenshots only to the program a desktop file names, by its path.
sed "s|^Exec=nexshot|Exec=/usr/bin/nexshot|" "$here/data/$id.desktop" | install -Dm644 /dev/stdin "$root/usr/share/applications/$id.desktop"
sed "s|nexshot --daemon|/usr/bin/nexshot --daemon|" "$here/data/nexshot-autostart.desktop" | install -Dm644 /dev/stdin "$root/etc/xdg/autostart/$id.desktop"
install -Dm644 "$here/data/icons/$id.svg" "$root/usr/share/icons/hicolor/scalable/apps/$id.svg"
install -Dm644 "$here/data/$id.metainfo.xml" "$root/usr/share/metainfo/$id.metainfo.xml"
install -Dm644 "$here/LICENSE" "$root/usr/share/licenses/nexshot/LICENSE"
install -Dm644 "$here/THIRD-PARTY.md" "$root/usr/share/licenses/nexshot/THIRD-PARTY.md"
install -Dm644 "$here/README.md" "$root/usr/share/doc/nexshot/README.md"
