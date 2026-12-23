#!/bin/sh
# Builds dist/CodePal-Rust-<version>-<arch>.dmg. Run on a Mac. Not notarized: after the first
# try, allow it in System Settings, Privacy & Security, Open Anyway.
set -e
cd "$(dirname "$0")/.."
version=$(scripts/version.sh)
cargo build --release --locked
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/dmg/CodePal Rust.app/Contents"
mkdir -p "$app/MacOS" "$app/Resources" "$work/icon.iconset"
cp target/release/codepal "$app/MacOS/codepal-rust"
cp LICENSE THIRD_PARTY.md "$app/Resources/"
scripts/licenses.py "$app/Resources/CRATES.txt"
for size in 16 32 128 256; do
  cp "packaging/icons/${size}x$size.png" "$work/icon.iconset/icon_${size}x$size.png"
done
cp packaging/icons/32x32.png "$work/icon.iconset/icon_16x16@2x.png"
cp packaging/icons/64x64.png "$work/icon.iconset/icon_32x32@2x.png"
cp packaging/icons/256x256.png "$work/icon.iconset/icon_128x128@2x.png"
cp packaging/icons/512x512.png "$work/icon.iconset/icon_256x256@2x.png"
cp packaging/icons/512x512.png "$work/icon.iconset/icon_512x512.png"
iconutil -c icns "$work/icon.iconset" -o "$app/Resources/icon.icns"
cat >"$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>CodePal Rust</string>
  <key>CFBundleIdentifier</key><string>one.cloudcode.codepal-rust</string>
  <key>CFBundleExecutable</key><string>codepal-rust</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
codesign --force --sign - "$work/dmg/CodePal Rust.app"
codesign --verify --strict "$work/dmg/CodePal Rust.app"
ln -s /Applications "$work/dmg/Applications"
mkdir -p dist
hdiutil create -quiet -ov -format UDZO -volname "CodePal Rust" -srcfolder "$work/dmg" "dist/CodePal-Rust-$version-$(uname -m).dmg"
