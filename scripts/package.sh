#!/bin/sh
# Builds the release files for this Mac into dist/. scripts/package.ps1 builds those of Windows.
# With --install it then installs them as your own build, in place of the sw8shop of this Mac.
set -eu
cd "$(dirname "$0")/.."
install=
[ "${1-}" != --install ] || install=1
# Cargo builds for this Mac, and the files are named for Apple silicon.
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "packaging needs a Mac with Apple silicon" >&2; exit 1; }

field() { sed -n "s/^$1 = \"\(.*\)\"/\1/p" "$2" | head -1; }
version=$(field version Cargo.toml)
# The window compares its own version with the daemon's to say when it is out of date.
[ "$(field version app/Cargo.toml)" = "$version" ] || { echo "app/Cargo.toml must have version $version" >&2; exit 1; }
addons=$(grep -v '^#' packaging/addons)
# Without the key, the public installer would trust no release.
[ -s packaging/allowed_signers ] || { echo "packaging/allowed_signers is missing" >&2; exit 1; }
commit=$(git describe --always --dirty --abbrev=12 --exclude='*')

./scripts/setup.sh
# No path of this computer in the binaries. The last match wins.
sep=$(printf '\037')
cargo_home=${CARGO_HOME:-$HOME/.cargo}
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=home${sep}--remap-path-prefix=$cargo_home=cargo${sep}--remap-path-prefix=$PWD=sw8shop"
export CARGO_ENCODED_RUSTFLAGS CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --release --locked -p sw8shop
(cd app && cargo build --release --locked)
target=${CARGO_TARGET_DIR:-target} app_target=${CARGO_TARGET_DIR:-app/target}

# notices <file> <folder>...: the licences of the crates in it.
notices() {
  file=$1; shift
  cargo run -q --release --locked -p sw8-notices -- "$file" aarch64-apple-darwin "$@"
}

# macOS knows an app by its signature: with an ad hoc one, each build is a new app that asks again for the
# microphone and notifications. A release sets SW8SHOP_SIGNING_KEYCHAIN to an open keychain with the
# certificate sw8shop.
identity=- keychain=${SW8SHOP_SIGNING_KEYCHAIN:-}
if [ -n "$keychain" ]; then
  identity=$(security find-certificate -c sw8shop -Z "$keychain" | sed -n 's/^SHA-1 hash: //p')
  [ -n "$identity" ] || { echo "$keychain has no certificate" >&2; exit 1; }
fi
sign() {
  if [ "$identity" = - ]; then codesign --force --sign - "$1"
  else codesign --force --timestamp=none --keychain "$keychain" --sign "$identity" "$1"; fi
}

out=$(mktemp -d "$PWD/.dist-XXXXXX")
work=$(mktemp -d)
trap 'rm -rf "$out" "$work"' EXIT
export COPYFILE_DISABLE=1
# Without the name of the user who builds it.
pack() {
  archive=$out/$1 folder=$2; shift 2
  tar -czf "$archive" --uid 0 --gid 0 --uname '' --gname '' -C "$folder" "$@"
}
# program <built file> <target>: the C++ code in Ghostty keeps a path in a message, which rustc cannot remap.
# Other text of the same length replaces it before the signature.
program() {
  cp "$1" "$2"
  ROOT=$PWD perl -pi -e 's/\Q$ENV{ROOT}\E/"_" x length $ENV{ROOT}/ge; s/\Q$ENV{HOME}\E/"_" x length $ENV{HOME}/ge' "$2"
  sign "$2"
  if strings -a "$2" | grep -qF -e "$HOME" -e /Users/; then echo "$2 contains local paths" >&2; exit 1; fi
}

cli=sw8shop-$version-macos-arm64.tar.gz
program "$target/release/sw8shop" "$work/sw8shop"
notices "$work/sw8shop-LICENSES.txt" crates/sw8shop
pack "$cli" "$work" sw8shop sw8shop-LICENSES.txt

app=$out/sw8shop.app/Contents
mkdir -p "$app/MacOS" "$app/Resources" "$work/AppIcon.iconset"
program "$app_target/release/sw8-app" "$app/MacOS/sw8-app"
cp "$work/sw8shop" "$app/MacOS/"
notices "$app/Resources/LICENSES.txt" app crates/sw8shop
sed "s/@VERSION@/$version/" packaging/Info.plist >"$app/Info.plist"
plutil -lint -s "$app/Info.plist"
icon() {
  case $1 in 16 | 32) from=app-icon-small ;; *) from=app-icon ;; esac
  sips -s format png -Z "$1" "brand/$from.svg" --out "$work/AppIcon.iconset/$2.png" >/dev/null
}
for size in 16 32 128 256 512; do
  icon $size "icon_${size}x$size"
  icon $((size * 2)) "icon_${size}x$size@2x"
done
iconutil -c icns "$work/AppIcon.iconset" -o "$app/Resources/AppIcon.icns"
sign "$out/sw8shop.app"
codesign --verify --deep --strict "$out/sw8shop.app"
app_file=sw8shop-app-$version-macos-arm64.tar.gz
pack "$app_file" "$out" sw8shop.app

# The public installers of macOS and Windows.
keys=$(cat packaging/allowed_signers)
for file in bootstrap.sh bootstrap.ps1; do sed "s|@KEYS@|$keys|" "packaging/$file" >"$out/$file"; done
# It names the official addons, each of which has its own signed list. One folder holds the files of
# every target.
named=$(for id in $addons; do printf '"%s"\n' "$id"; done | paste -sd, -)
# A client says before an update if it could not reach the computer after it.
protocol=$(sed -n 's/^pub const OLDEST_PROTOCOL: u32 = \([0-9]*\);.*/\1/p' crates/protocol/src/*.rs)
[ -n "$protocol" ] || { echo "package: no OLDEST_PROTOCOL" >&2; exit 1; }
printf '{"version":"%s","protocol":%s,"commit":"%s","addons":[%s]}\n' "$version" "$protocol" "$commit" "$named" >"$out/release.json"
(cd "$out" && shasum -a 256 release.json ./*.tar.gz | sed 's|\./||' >SHA256SUMS)
chmod 755 "$out"
rm -rf dist
mv "$out" dist
ls -l dist

[ -n "$install" ] || exit 0
# Beside its place, so that each file moves there by a rename.
mkdir -p "$HOME/.local/bin"
new=$(mktemp -d "$HOME/.local/bin/.sw8shop-XXXXXX")
trap 'rm -rf "$out" "$work" "$new"' EXIT
for file in "$cli" "$app_file"; do tar -xzf "dist/$file" -C "$new"; done
"$new/sw8shop" install "$new"
echo "Installed your own build of sw8shop $version"
