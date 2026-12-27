#!/bin/sh
# Xcode runs this before it compiles the Swift files: it builds mobile/core for the platform of the build.
set -eu
root="$(cd "$(dirname "$0")/../.." && pwd)"
case "$PLATFORM_NAME" in
  iphonesimulator) target=aarch64-apple-ios-sim ;;
  iphoneos) target=aarch64-apple-ios ;;
  *) echo "error: no Rust target for $PLATFORM_NAME" >&2; exit 1 ;;
esac
# Xcode's SDKROOT and flags are for iOS, and Cargo also builds programs for this Mac. Zig builds Ghostty VT,
# for iOS only in ReleaseFast: in its other modes zig 0.17.0 fails in its own std/Io/Threaded.zig.
run_cargo() {
  env -i HOME="$HOME" PATH="$root/.tools/cargo/bin:$root/.tools/zig:/usr/bin:/bin:/usr/sbin:/sbin" \
    RUSTUP_HOME="$root/.tools/rustup" CARGO_HOME="$root/.tools/cargo" CARGO_TARGET_DIR="$root/target" \
    IPHONEOS_DEPLOYMENT_TARGET="$IPHONEOS_DEPLOYMENT_TARGET" LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast \
    cargo "$@"
}
run_cargo build --release --locked --target "$target" --manifest-path "$root/mobile/core/Cargo.toml"
mkdir -p "$DERIVED_FILE_DIR"
cp "$root/target/$target/release/libsw8_mobile.a" "$DERIVED_FILE_DIR/"

# What the app shows under Privacy > Licences.
licences="$TARGET_BUILD_DIR/$UNLOCALIZED_RESOURCES_FOLDER_PATH/Licences.txt"
mkdir -p "$(dirname "$licences")"
cp "$root/mobile/WebRTC/LICENSES.txt" "$licences"
echo >> "$licences"
cd "$root"
run_cargo run --release -q --locked -p sw8-notices -- "$licences" "$target" mobile/core
