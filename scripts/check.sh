#!/bin/sh
# The full gate: format, lint, build the real binaries, run every test.
set -eu
cd "$(dirname "$0")/.."
# Of the agent that runs this: no test may reach its sw8shop.
unset SW8SHOP_HOME SW8SHOP_TERMINAL
# The addons too, which are workspaces of their own.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
# For the speech model of Dictation, from setup.sh. In a package, MLX lies beside the program.
export CMAKE="$PWD/.tools/cmake/bin/cmake"
export DYLD_FALLBACK_LIBRARY_PATH="$PWD/.tools/mlx/lib:/usr/local/lib:/usr/lib"
scripts/hooks/pre-push
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
scripts/test.sh
# Each official addon is a workspace of its own, at the commit that its submodule names.
for addon in addons/*/; do
  (cd "$addon" && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked)
done
