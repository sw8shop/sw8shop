#!/bin/sh
# Installs rustup with the iOS targets and the Zig of Ghostty VT into .tools/ (no global install), for
# scripts/core.sh.
set -eu
cd "$(dirname "$0")/../.."
export RUSTUP_HOME="$PWD/.tools/rustup" CARGO_HOME="$PWD/.tools/cargo"
if [ ! -x .tools/cargo/bin/rustup ]; then
  mkdir -p .tools
  curl -fsSL --retry 5 -o .tools/rustup-init "https://static.rust-lang.org/rustup/dist/$(uname -m | sed s/arm64/aarch64/)-apple-darwin/rustup-init"
  chmod +x .tools/rustup-init
  .tools/rustup-init -y --no-modify-path --default-toolchain none --profile minimal
  rm .tools/rustup-init
fi
# The version of rust-toolchain.toml.
.tools/cargo/bin/rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" \
  --profile minimal --target aarch64-apple-ios --target aarch64-apple-ios-sim
./scripts/setup.sh
