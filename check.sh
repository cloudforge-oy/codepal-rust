#!/bin/sh
# Every check, with its raw output. The smoke test needs the network; it spends credit only when
# CLOUDCODE_TOKEN is set. The browser tests need Chrome or Edge.
cd "$(dirname "$0")" || exit 1
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
failed=0
# run <name> <command...>: its output goes to a log, which `show` prints.
run() {
  log=$logs/$1
  shift
  { echo "\$ $*"; "$@" 2>&1 || { echo "FAILED ($?): $*"; touch "$logs/failed"; }; echo; } >"$log"
}
show() { for name in "$@"; do cat "$logs/$name"; done; }
# These share the build folder, so one after another.
run fmt cargo fmt --check
run clippy cargo clippy --quiet --all-targets -- -D warnings
run build cargo test --quiet --no-run
show fmt clippy build
# With everything built, these can run side by side.
run snap ./snap.sh &
run smoke cargo run --quiet --example smoke &
run lib cargo test --lib &
run session cargo test --no-fail-fast --test agent --test app_files --test mcp --test ui &
run browser cargo test --test browser &
wait
show lib session browser smoke snap
[ -e "$logs/failed" ] && failed=1
ls screenshots
[ $failed = 0 ] && echo "ALL CHECKS PASSED"
exit $failed
