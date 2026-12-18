#!/bin/sh
# Installs each package in a fresh container of its distribution, with the
# distribution's own package manager and its recommended packages, as on a desktop, and checks that nexshot finds all it
# needs. Run packaging/build.sh first.
#   packaging/test.sh [image ...]
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
docker=${DOCKER:-docker}
images=${*:-"ubuntu:22.04 ubuntu:24.04 ubuntu:26.04 debian:12 debian:13 fedora:latest opensuse/tumbleweed archlinux:latest"}
failed=""

for image in $images; do
    case $image in
        ubuntu:*|debian:*) install='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -qq -y --no-install-recommends ./dist/nexshot_*.deb' ;;
        fedora:*) install='dnf -y -q --setopt=install_weak_deps=True install ./dist/nexshot-*.fedora.x86_64.rpm' ;;
        opensuse/*) install='zypper -n -q --no-gpg-checks install --recommends --allow-unsigned-rpm ./dist/nexshot-*.suse.x86_64.rpm' ;;
        archlinux:*) install='pacman -Syu --noconfirm -q >/dev/null && pacman -U --noconfirm ./dist/nexshot-*.pkg.tar.zst' ;;
        *) echo "unknown image $image"; continue ;;
    esac
    echo "== $image"
    # As on GNOME, so the area cut for the portal counts as needed.
    if $docker run --rm -v "$here/dist:/src/dist:ro" -w /src "$image" sh -c "
        $install >/tmp/install.log 2>&1 || { tail -20 /tmp/install.log; exit 1; }
        nexshot --version &&
        XDG_CURRENT_DESKTOP=GNOME nexshot --check &&
        NEXSHOT_NEED_GST=1 ./dist/nexshot-tests --quiet the_cut_works_in_gstreamer &&
        ./dist/nexshot-tests --quiet --nocapture every_encoder_takes_the_frames &&
        ./dist/nexshot-tests --quiet --nocapture a_killed_recording_still_plays &&
        test -f /usr/share/applications/io.github.derkezorm.nexshot.desktop &&
        test -f /etc/xdg/autostart/io.github.derkezorm.nexshot.desktop
    "; then
        echo "   passed"
    else
        echo "   FAILED"
        failed="$failed $image"
    fi
done
if [ -n "$failed" ]; then
    echo "failed:$failed"
    exit 1
fi
echo "all passed"
