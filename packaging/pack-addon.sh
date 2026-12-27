#!/bin/sh
# Builds an official addon and writes <out folder>/sw8shop-addon-<id>-<version>-macos-arm64.tar.gz. Prints the entry of
# the signed list that <sw8shop> makes for it.
#   sh packaging/pack-addon.sh <addon folder> <out folder> <sw8shop>
# The addon folder holds its crate and, in package/, its files with sw8shop-addon.toml. Only committed
# package files go in, so no local state does.
set -eu
folder=$(cd "$1" && pwd) out=$(cd "$2" && pwd) cli=$3
field() { sed -n "s/^$1 = \"\(.*\)\"/\1/p" "$2" | head -1; }
root=$(git -C "$folder" rev-parse --show-toplevel)
# From a subfolder, git archive would take only the paths below it.
package_tree=HEAD:$(git -C "$folder" rev-parse --show-prefix)package
id=$(git -C "$root" show "$package_tree/sw8shop-addon.toml" | field id /dev/stdin)

# No path of this computer in the binary. The last match wins.
sep=$(printf '\037')
cargo_home=${CARGO_HOME:-$HOME/.cargo}
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=home${sep}--remap-path-prefix=$cargo_home=cargo${sep}--remap-path-prefix=$root=sw8shop"
export CARGO_ENCODED_RUSTFLAGS CARGO_PROFILE_RELEASE_STRIP=symbols COPYFILE_DISABLE=1
# For Dictation: the CMake and the MLX of setup.sh, and code for every Mac, not only for this one.
tools=$(cd "$(dirname "$0")/.." && pwd)/.tools
CMAKE=$tools/cmake/bin/cmake MLX=$tools/mlx GGML_NATIVE=OFF
# Its C and C++ name their source files too.
CFLAGS=-ffile-prefix-map=$HOME=home CXXFLAGS=-ffile-prefix-map=$HOME=home
export CMAKE MLX GGML_NATIVE CFLAGS CXXFLAGS
built=$(cargo build --release --locked --manifest-path "$folder/Cargo.toml" --message-format=json-render-diagnostics |
  jq -r --arg name "sw8shop-$id" 'select(.reason == "compiler-artifact" and .target.name == $name) | .executable')
[ -n "$built" ] || { echo "the crate in $folder has no program sw8shop-$id" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
package=$work/sw8shop-addon-$id
mkdir -p "$package/bin"
git -C "$root" archive "$package_tree" | tar -xf - -C "$package"
cp "$built" "$package/bin/sw8shop-$id"
if otool -L "$built" | grep -qF @rpath/libmlx.dylib; then
  mkdir "$package/lib"
  cp "$MLX/lib/libmlx.dylib" "$MLX/lib/libjaccl.dylib" "$MLX/lib/mlx.metallib" "$package/lib"
  cp "$MLX/LICENSE" "$package/lib/mlx-LICENSE.txt"
  codesign --force --sign - "$package"/lib/*.dylib
  # MLX names the folder of the computer that built it, so only this one's counts.
  if strings -a "$package"/lib/*.dylib | grep -qF "$HOME"; then
    echo "a library of sw8shop-$id contains local paths" >&2
    exit 1
  fi
fi
# The voice of Dictation, a program in C++.
if [ -f "$folder/voice/CMakeLists.txt" ]; then
  voice=${CARGO_TARGET_DIR:-$folder/target}/voice
  "$CMAKE" -S "$folder/voice" -B "$voice" -DCMAKE_BUILD_TYPE=Release -DZONOS="$tools/zonos" \
    -DCMAKE_OSX_DEPLOYMENT_TARGET=15.0 >&2
  "$CMAKE" --build "$voice" -j "$(sysctl -n hw.ncpu)" --target sw8shop-voice >&2
  cp "$voice/sw8shop-voice" "$package/bin"
  strip -x "$package/bin/sw8shop-voice"
  codesign --force --sign - "$package/bin/sw8shop-voice"
fi
codesign --force --sign - "$package/bin/sw8shop-$id"
if strings -a "$package"/bin/* | grep -qF -e "$HOME" -e /Users/; then
  echo "sw8shop-$id contains local paths" >&2
  exit 1
fi
cargo run -q --release --locked --manifest-path "$(dirname "$tools")/Cargo.toml" -p sw8-notices -- \
  "$package/LICENSES.txt" aarch64-apple-darwin "$folder" >&2
entry=$("$cli" --json addon digest "$package")
# Without the name of the user who builds it.
tar -czf "$out/sw8shop-addon-$id-$(field version "$package/sw8shop-addon.toml")-macos-arm64.tar.gz" \
  --uid 0 --gid 0 --uname '' --gname '' -C "$work" "sw8shop-addon-$id"
echo "$entry"
