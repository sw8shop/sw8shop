#!/bin/sh
# Installs into .tools/ the pinned Zig that builds Ghostty VT, and for the Dictation addon CMake, MLX, the
# library that runs its speech model, and the source of its voice (no global install).
set -eu
cd "$(dirname "$0")/.."
V=0.17.0
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "setup needs a Mac with Apple silicon" >&2; exit 1; }
git config core.hooksPath scripts/hooks
mkdir -p .tools
if [ "$(.tools/zig/zig version 2>/dev/null)" != "$V" ]; then
  curl -fL -sS --retry 5 --retry-all-errors -o .tools/zig.tar.xz "https://ziglang.org/download/$V/zig-aarch64-macos-$V.tar.xz"
  echo "b607e9b9234790a008116ae5bdb71c6243b84b9fb42a53a9e70fde41c06c536a  .tools/zig.tar.xz" | shasum -a 256 -c -
  rm -rf .tools/zig && mkdir .tools/zig
  tar -xJf .tools/zig.tar.xz -C .tools/zig --strip-components 1
  rm .tools/zig.tar.xz
fi
echo "zig $(.tools/zig/zig version) ready"
C=4.5.2
if [ "$(.tools/cmake/bin/cmake --version 2>/dev/null | head -1)" != "cmake version $C" ]; then
  curl -fL -sS --retry 5 --retry-all-errors -o .tools/cmake.tar.gz "https://github.com/Kitware/CMake/releases/download/v$C/cmake-$C-macos-universal.tar.gz"
  echo "55d0cc30ab949dfa074a84cce5b90b45554ed035e032cd6470bc8dae09e86778  .tools/cmake.tar.gz" | shasum -a 256 -c -
  rm -rf .tools/cmake && mkdir .tools/cmake
  tar -xzf .tools/cmake.tar.gz -C .tools/cmake --strip-components 3
  rm .tools/cmake.tar.gz
fi
echo "cmake $C ready"
M=0.33.0
if [ ! -f ".tools/mlx/$M" ]; then
  # A Python wheel is a zip. This one is for macOS 15 and later.
  curl -fL -sS --retry 5 --retry-all-errors -o .tools/mlx.zip "https://files.pythonhosted.org/packages/40/38/cf323af2368b4475c7d61fec941e39c7d70f5c0f1d2908abbb3ee32209a7/mlx_metal-$M-py3-none-macosx_15_0_arm64.whl"
  echo "fa23fed91f314ab5582aafc3aef731d16b4f0ac311322363fa604817cdbaa193  .tools/mlx.zip" | shasum -a 256 -c -
  rm -rf .tools/mlx .tools/mlx.new
  unzip -q .tools/mlx.zip -d .tools/mlx.new
  mv .tools/mlx.new/mlx .tools/mlx
  mv ".tools/mlx.new/mlx_metal-$M.dist-info/licenses/LICENSE" .tools/mlx/LICENSE
  rm -r .tools/mlx.new .tools/mlx.zip
  touch ".tools/mlx/$M"
fi
echo "mlx $M ready"
# The source of the voice for calls. A commit names its content, so it needs no checksum.
Z=77a3bafdeb2eb2b99d1c15d2bf3339b6062bfc74
if [ ! -f ".tools/zonos/$Z" ]; then
  rm -rf .tools/zonos && git init -q .tools/zonos
  git -C .tools/zonos fetch -q --depth 1 https://github.com/Zyphra/ZONOS3-Mini "$Z"
  git -C .tools/zonos checkout -q FETCH_HEAD
  git -C .tools/zonos submodule update -q --init --depth 1 servers/ggml/ggml third_party/zyphra-textnorm
  touch ".tools/zonos/$Z"
fi
echo "zonos $Z ready"
