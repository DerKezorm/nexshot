#!/bin/sh
# Builds every package in containers, so nothing on this machine matters:
#   dist/nexshot_<v>_amd64.deb          Debian 12+, Ubuntu 22.04+
#   dist/nexshot-<v>-1.fedora.x86_64.rpm  Fedora
#   dist/nexshot-<v>-1.suse.x86_64.rpm    openSUSE Tumbleweed
#   dist/nexshot-<v>-1-x86_64.pkg.tar.zst Arch and its family
# The binary is built on Ubuntu 22.04, so it runs wherever glibc is 2.35 or newer.
#   packaging/build.sh
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
docker=${DOCKER:-docker}
# The address commits are made with; the repository itself names none.
maintainer="DerKezorm <$(git config user.email)>"
rm -rf dist && mkdir -p dist

echo "== third-party licences"
python3 packaging/third_party.py > THIRD-PARTY.md

echo "== binary (Ubuntu 22.04)"
$docker run --rm -v "$here:/src" -v nexshot-cargo:/root/.cargo -v nexshot-rustup:/root/.rustup -w /src ubuntu:22.04 sh -euc '
    export DEBIAN_FRONTEND=noninteractive PATH=/root/.cargo/bin:$PATH
    apt-get update -qq && apt-get install -qq -y curl gcc libc6-dev pkg-config libxkbcommon-dev >/dev/null
    command -v cargo >/dev/null || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null
    rustup -q toolchain install stable --profile minimal >/dev/null
    cargo build --release --locked --target-dir target/ubuntu2204
    # The tests as a program, for the package checks on each distribution.
    cargo test --release --locked --target-dir target/ubuntu2204 --no-run --message-format=json \
        | sed -n "s/.*\"executable\":\"\([^\"]*\/nexshot-[^\"]*\)\".*/\1/p" | head -1 | xargs -I{} cp {} dist/nexshot-tests
    chown -R '"$(id -u):$(id -g)"' target/ubuntu2204 dist
'
bin=target/ubuntu2204/release/nexshot

echo "== .deb"
$docker run --rm -v "$here:/src" -w /src -e MAINTAINER="$maintainer" ubuntu:22.04 sh -euc '
    root=$(mktemp -d)
    sh packaging/stage.sh '"$bin"' "$root"
    sh packaging/deb/build.sh "$root" '"$version"' dist
    chown '"$(id -u):$(id -g)"' dist/*.deb
'

echo "== .rpm (Fedora, openSUSE)"
$docker run --rm -v "$here:/src" -w /src fedora:latest sh -euc '
    dnf -q -y install rpm-build >/dev/null
    root=$(mktemp -d)
    sh packaging/stage.sh '"$bin"' "$root"
    for flavor in fedora suse; do
        rpmbuild -bb --quiet --define "_root $root" --define "_version '"$version"'" --define "flavor $flavor" \
            --define "_rpmdir /src/dist" --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
            packaging/rpm/nexshot.spec
    done
    chown '"$(id -u):$(id -g)"' dist/*.rpm
'

echo "== Arch package (makepkg from the sources)"
work=$(mktemp -d)
cp packaging/arch/PKGBUILD "$work/"
# The sources as they are now, under the name the PKGBUILD downloads.
ref=$(git stash create)
git archive --prefix "nexshot-$version/" -o "$work/nexshot-$version.tar.gz" "${ref:-HEAD}"
$docker run --rm -v "$work:/build" -v "$here/dist:/dist" -v nexshot-cargo-arch:/home/builder/.cargo archlinux:latest sh -euc '
    pacman -Syu --noconfirm --needed base-devel sudo >/dev/null 2>&1
    useradd -m builder 2>/dev/null || true
    echo "builder ALL=(ALL) NOPASSWD: ALL" > /etc/sudoers.d/builder
    chown -R builder /build /home/builder
    # -s installs what the PKGBUILD depends on, as on a real Arch machine.
    su builder -c "cd /build && makepkg -s --noconfirm" > /build/makepkg.log 2>&1 || { tail -40 /build/makepkg.log; exit 1; }
    cp /build/*.pkg.tar.zst /dist/
    chown '"$(id -u):$(id -g)"' /dist/*.pkg.tar.zst
'
rm -rf "$work"
ls -la dist
