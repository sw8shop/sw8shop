#!/bin/sh
# Runs the test programs of the workspace, or of one of its crates, four at a time.
#   scripts/test.sh [crate]
set -eu
cd "$(dirname "$0")/.."
# Of the agent that runs this: no test may reach its sw8shop.
unset SW8SHOP_HOME SW8SHOP_TERMINAL
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
# The tests of other crates run these programs.
cargo build --workspace
logs=$(mktemp -d /tmp/sw8-test-XXXXXX)
trap 'rm -rf "$logs"' EXIT
if [ $# = 0 ]; then set -- --workspace; else set -- -p "$1"; fi
# Each line: the folder of the crate, where its test runs, and the program.
cargo test "$@" --no-run --message-format=json-render-diagnostics >"$logs/built"
jq -r 'select(.profile.test and .executable) | "\(.manifest_path | rtrimstr("/Cargo.toml")) \(.executable)"' \
  "$logs/built" >"$logs/list"
# xargs ends with an error if one of them does, after all have run.
xargs -n2 -P4 sh -c '
  log=$0/${2##*/}
  if (cd "$1" && CARGO_MANIFEST_DIR=$1 "$2") >"$log" 2>&1; then
    echo "${2##*/}: $(grep "^test result" "$log")"
  else
    echo "== FAILED: $2"; cat "$log"; exit 1
  fi' "$logs" <"$logs/list"
