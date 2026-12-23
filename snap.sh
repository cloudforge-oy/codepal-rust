#!/bin/sh
# Renders every scene, light and dark, to screenshots/. No key or network is used.
set -e
cd "$(dirname "$0")"
cargo build --quiet
mkdir -p screenshots
for scene in empty main approval diff browser recording download mcp mcp-form connect confirm trust; do
  for theme in light dark; do echo "$scene $theme"; done
done | xargs -P 4 -L 1 sh -c 'target/debug/codepal demo/workspace --snap "screenshots/$0-$1.png" \
  --scene "$0" --theme "$1" --size 1280x800 --scale 1 2>"screenshots/$0-$1.log"'
