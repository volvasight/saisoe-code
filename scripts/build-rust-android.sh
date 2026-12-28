#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"

if [[ -n "${ANDROID_NDK_HOME:-}" && -d "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin" ]]; then
  NDK_DIR="$ANDROID_NDK_HOME"
elif [[ -n "${NDK_VERSION:-}" && -d "$ANDROID_HOME/ndk/$NDK_VERSION/toolchains/llvm/prebuilt/linux-x86_64/bin" ]]; then
  NDK_DIR="$ANDROID_HOME/ndk/$NDK_VERSION"
elif [[ -d "$ANDROID_HOME/ndk" ]]; then
  LATEST_NDK="$(ls -1 "$ANDROID_HOME/ndk" | sort -V | tail -n 1 || true)"
  NDK_DIR="${LATEST_NDK:+$ANDROID_HOME/ndk/$LATEST_NDK}"
else
  NDK_DIR=""
fi

NDK_BIN="${NDK_DIR:+$NDK_DIR/toolchains/llvm/prebuilt/linux-x86_64/bin}"
if [[ -z "$NDK_BIN" || ! -d "$NDK_BIN" ]]; then
  echo "ERROR: Android NDK LLVM bin not found (set ANDROID_NDK_HOME or install under \$ANDROID_HOME/ndk/)" >&2
  exit 1
fi

echo "Using Android NDK: $NDK_DIR"
export TARGET_CC="$NDK_BIN/aarch64-linux-android28-clang"
export TARGET_CXX="$NDK_BIN/aarch64-linux-android28-clang++"
export TARGET_AR="$NDK_BIN/llvm-ar"
export CC_aarch64_linux_android="$TARGET_CC"
export CXX_aarch64_linux_android="$TARGET_CXX"
export AR_aarch64_linux_android="$TARGET_AR"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TARGET_CC"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"

cd "$ROOT"
echo "Cross-compiling saisoe-daemon, saisoe-box, and saisoe-ctl for aarch64-linux-android..."
cargo build --release --target aarch64-linux-android \
  -p saisoe-daemon \
  -p saisoe-box \
  -p saisoe-mcp

ls -lh "$ROOT/target/aarch64-linux-android/release/saisoe-daemon" \
       "$ROOT/target/aarch64-linux-android/release/saisoe-box" \
       "$ROOT/target/aarch64-linux-android/release/saisoe-ctl"
