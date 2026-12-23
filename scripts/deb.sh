#!/bin/sh
# Builds dist/codepal-rust_<version>_<arch>.deb. Needs dpkg-dev.
set -e
cd "$(dirname "$0")/.."
version=$(scripts/version.sh)
arch=$(dpkg --print-architecture)
cargo build --release --locked
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
install -Dm755 target/release/codepal "$root/usr/bin/codepal-rust"
install -Dm644 packaging/codepal-rust.desktop "$root/usr/share/applications/codepal-rust.desktop"
for icon in packaging/icons/*.png; do
  size=$(basename "$icon" .png)
  install -Dm644 "$icon" "$root/usr/share/icons/hicolor/$size/apps/codepal-rust.png"
done
install -Dm644 LICENSE "$root/usr/share/doc/codepal-rust/copyright"
install -Dm644 THIRD_PARTY.md "$root/usr/share/doc/codepal-rust/THIRD_PARTY.md"
scripts/licenses.py "$root/usr/share/doc/codepal-rust/CRATES.txt"
# What the program links to, with the versions it needs.
mkdir "$work/debian"
echo "Source: codepal-rust" >"$work/debian/control"
libs=$(cd "$work" && dpkg-shlibdeps -O "$root/usr/bin/codepal-rust" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
[ -n "$libs" ]
mkdir "$root/DEBIAN"
# Libraries opened at run time are not in $libs: the window system's and Vulkan's.
cat >"$root/DEBIAN/control" <<CONTROL
Package: codepal-rust
Version: $version
Architecture: $arch
Maintainer: CloudForge Oy <hello@cloudcode.one>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $libs, libfontconfig1, libvulkan1, libwayland-client0, libx11-6, libxcb1, libxkbcommon0, libxkbcommon-x11-0
Recommends: mesa-vulkan-drivers | vulkan-icd, xdg-desktop-portal, gnome-keyring | kwalletmanager
Suggests: google-chrome-stable
Section: devel
Priority: optional
Homepage: https://cloudcode.one
Description: Coding agent with a file explorer and an editor
 CodePal in Rust: an agent that reads, edits and runs code in the folder you
 open, uses a browser, and asks before it changes anything.
CONTROL
mkdir -p dist
dpkg-deb --root-owner-group -Zxz --build "$root" "dist/codepal-rust_${version}_$arch.deb"
