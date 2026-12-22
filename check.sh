#!/bin/sh
# Every check, with its raw output. The smoke test needs the network; it spends credit only when
# CLOUDCODE_TOKEN is set.
cd "$(dirname "$0")" || exit 1
failed=0
run() {
  echo "\$ $*"
  "$@" 2>&1 || { echo "FAILED ($?): $*"; failed=1; }
  echo
}
run cargo fmt --check
run cargo clippy --quiet --all-targets -- -D warnings
run cargo test --no-fail-fast
run cargo run --quiet --example smoke
run ./snap.sh
run ls screenshots
[ $failed = 0 ] && echo "ALL CHECKS PASSED"
exit $failed
