#!/bin/sh
# The checks of a release, which run once on its commit before the tag, on a Mac with Apple silicon.
# The gate, the app with its flow test in a real window, the installer, and the published addons with this build.
set -eu
cd "$(dirname "$0")/.."
# Of the agent that runs this: no test may reach its sw8shop.
unset SW8SHOP_HOME SW8SHOP_TERMINAL
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}" CARGO_NET_RETRY=10
step() { printf '\n== %s\n' "$1"; }
step "tools"
sw_vers
xcodebuild -version
# Without rustup, as with Rust from Homebrew, the compiler must be that version: the lints belong to it.
! command -v rustup >/dev/null || rustup toolchain install
rustc --version | grep -qF "rustc $(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml) " ||
  { echo "rust-toolchain.toml names another Rust than $(rustc --version)" >&2; exit 1; }
./scripts/setup.sh
# Also stops here if a lock file is not up to date.
cargo fetch --locked
(cd app && cargo fetch --locked)
for addon in addons/*/; do (cd "$addon" && cargo fetch --locked); done

step "build"
cargo build --workspace
(cd app && cargo test --locked --no-run)
# The flow mostly waits for its window, so it runs beside the rest. It gets a copy of sw8shop, because the
# suite can build that file again meanwhile.
flow=$(mktemp -d /tmp/sw8-XXXXXX)
cp "$CARGO_TARGET_DIR/debug/sw8shop" "$flow/"
(cd app && SW8SHOP_BIN=$flow/sw8shop exec cargo test --locked --test flow) >"$flow/log" 2>&1 &
window=$!
# Also when another step fails: the flow stops its own daemons at its end.
trap 'wait "$window" 2>/dev/null || true; rm -rf "$flow"' EXIT

step "gate"
./scripts/check.sh

step "app"
(cd app && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked --lib --bins)

step "installer"
./packaging/test.sh

step "the newest published release of each official addon, with this build"
(
  HOME=$(mktemp -d /tmp/sw8-XXXXXX) PATH=/usr/bin:/bin:/usr/sbin:/sbin SW8SHOP_DISCOVERY=off
  export HOME PATH SW8SHOP_DISCOVERY
  unset SW8SHOP_HOME SW8SHOP_TERMINAL
  cli=$CARGO_TARGET_DIR/debug/sw8shop
  trap '"$cli" daemon stop >/dev/null 2>&1 || true; rm -rf "$HOME"' EXIT
  # From sw8shop.com, as a user's sw8shop gets them, signed with the release key.
  for id in $(grep -v '^#' packaging/addons); do
    list=$(curl -sS --retry 3 --max-time 60 -w '%{http_code}' -o "$HOME/list" "https://sw8shop.com/updates/stable/addons/$id/addons.json")
    case $list in
      200) ;;
      # An addon that this release adds: publishing it gives it a list.
      404) echo "$id has no release yet"; continue ;;
      *) echo "the list of $id: HTTP $list" >&2; exit 1 ;;
    esac
    version=$(jq -r '.addons[].version' "$HOME/list" | sort -V | tail -1)
    [ -n "$version" ] || { echo "$id has no release yet"; continue; }
    "$cli" addon install "$id" >/dev/null
    echo "$id $version installs"
  done
)

step "the last release and this build together"
last=$(scripts/last-release.sh)
"$last" --version
# Its client with this daemon, and then this client with its daemon.
SW8SHOP_LAST=$last cargo test -p sw8shop --test last_release -- --ignored
SW8SHOP_BIN=$last cargo test -p sw8-peer --test ssh
SW8SHOP_BIN=$last cargo test -p sw8-client --lib a_computer_shows

step "window"
wait "$window" || { cat "$flow/log"; exit 1; }
cat "$flow/log"

# Nothing above may have changed the source.
[ -z "$(git status --porcelain)" ] || { git status --short; exit 1; }
