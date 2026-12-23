#!/bin/sh
# Builds dist/CodePal-Rust-Setup-<version>.exe and a zip. Run in Git Bash; needs NSIS and 7-Zip.
set -e
cd "$(dirname "$0")/.."
version=$(scripts/version.sh)
cargo build --release --locked
rm -rf dist/windows
mkdir -p dist/windows
cp target/release/codepal.exe dist/windows/codepal-rust.exe
cp LICENSE dist/windows/LICENSE.txt
cp THIRD_PARTY.md dist/windows/
python scripts/licenses.py dist/windows/CRATES.txt
makensis=$(command -v makensis || echo "/c/Program Files (x86)/NSIS/makensis.exe")
# NSIS looks for files beside the script, so give it whole paths; its wildcards need backslashes.
here=$(cygpath -w "$PWD")
"$makensis" -V2 "-DVERSION=$version" "-DSOURCE_DIR=$here\\dist\\windows" "-DICON_FILE=$here\\packaging\\icon.ico" \
  "-DOUT_FILE=$here\\dist\\CodePal-Rust-Setup-$version.exe" packaging/installer.nsi
rm -f "dist/CodePal-Rust-$version-win.zip"
7z a -bso0 "dist/CodePal-Rust-$version-win.zip" ./dist/windows/*
