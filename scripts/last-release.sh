#!/bin/sh
# Prints the path of the published sw8shop for this Mac, from sw8shop.com as a user gets it. It stays in
# target/last-release, so that each release is downloaded once.
set -eu
cd "$(dirname "$0")/.."
fail() { echo "last-release: $*" >&2; exit 1; }
live=$(mktemp -d /tmp/sw8-live-XXXXXX)
trap 'rm -rf "$live"' EXIT
trap 'exit 1' HUP INT TERM
# A stalled download would hold the caller.
get() { curl -fsS --retry 3 --max-time 900 -o "$live/$1" "https://sw8shop.com/updates/stable/$1"; }
# Each file is read only after the signed SHA256SUMS names it with its digest.
signed() {
  awk -v f="$1" '$2 == f' "$live/SHA256SUMS" | (cd "$live" && shasum -a 256 -c - >/dev/null 2>&1) ||
    fail "$1 is not the file that sw8shop.com signed"
}
get SHA256SUMS
get SHA256SUMS.sig
ssh-keygen -Y verify -f packaging/allowed_signers -I sw8shop -n sw8shop-release -s "$live/SHA256SUMS.sig" \
  <"$live/SHA256SUMS" >/dev/null
get release.json
signed release.json
version=$(jq -r .version "$live/release.json")
kept=$PWD/target/last-release/$version
if [ ! -x "$kept/sw8shop" ]; then
  archive=sw8shop-$version-macos-arm64.tar.gz
  get "$archive"
  signed "$archive"
  rm -rf target/last-release
  mkdir -p "$kept"
  tar -xzf "$live/$archive" -C "$kept"
fi
echo "$kept/sw8shop"
