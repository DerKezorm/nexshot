#!/bin/sh
# Builds nexshot and installs it for the current user (no root needed).
#   ./install.sh            build and install into ~/.local
#   ./install.sh uninstall  remove it again
set -e
prefix="${PREFIX:-$HOME/.local}"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
id=io.github.derkezorm.nexshot

if [ "$1" = uninstall ]; then
    pkill -x nexshot 2>/dev/null || true
    rm -f "$prefix/bin/nexshot" "$apps/$id.desktop" "$autostart/$id.desktop" "$icons/$id.svg"
    echo "nexshot removed (settings stay in ~/.config/nexshot)"
    exit 0
fi

cargo build --release
install -Dm755 target/release/nexshot "$prefix/bin/nexshot"
# Exec must name the installed binary, KWin compares paths.
sed "s|^Exec=nexshot|Exec=$prefix/bin/nexshot|" data/$id.desktop | install -Dm644 /dev/stdin "$apps/$id.desktop"
sed "s|nexshot --daemon|$prefix/bin/nexshot --daemon|" data/nexshot-autostart.desktop | install -Dm644 /dev/stdin "$autostart/$id.desktop"
install -Dm644 data/icons/$id.svg "$icons/$id.svg"
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf "${icons%/scalable/apps}" 2>/dev/null || true
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true

# Restart the background instance so it runs the new build.
pkill -x nexshot 2>/dev/null || true
sleep 0.3
# Messages go to the journal: journalctl --user -t nexshot
setsid systemd-cat -t nexshot "$prefix/bin/nexshot" --daemon < /dev/null &
echo "nexshot installed to $prefix/bin/nexshot and started."
echo "On first start nexshot binds Meta+Shift+S on KDE Plasma and GNOME if it is free;"
echo "otherwise see Settings > Shortcuts. 'nexshot --check' shows what is missing."
