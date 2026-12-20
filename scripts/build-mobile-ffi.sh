#!/usr/bin/env bash
# Builds crates/mobile-ffi for Android and generates its Kotlin bindings, into android/media/generated/
# (gitignored): jniLibs/<abi>/libtgd_mobile_ffi.so and kotlin/dev/tgd/ffi/tgd_mobile_ffi.kt.
# android/media's Gradle build runs this before it compiles (task buildRustFfi).
#
#   scripts/build-mobile-ffi.sh [--release] [abi …]    # default ABIs: arm64-v8a armeabi-v7a x86_64
#
# Needs cargo-ndk, the Rust Android targets, and ANDROID_NDK_HOME (or ANDROID_HOME with ndk/<version>).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/android/media/generated"
profile=debug
cargo_profile=()
abis=()
for arg in "$@"; do
  case "$arg" in
    --release) profile=release; cargo_profile=(--release) ;;
    *) abis+=("$arg") ;;
  esac
done
[[ ${#abis[@]} -gt 0 ]] || abis=(arm64-v8a armeabi-v7a x86_64)

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  ndk="$(ls -d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -1 || true)"
  [[ -n "$ndk" ]] || { echo "Set ANDROID_NDK_HOME or ANDROID_HOME (with an ndk/ folder)" >&2; exit 1; }
  export ANDROID_NDK_HOME="$ndk"
fi

cd "$root"
targets=()
for abi in "${abis[@]}"; do targets+=(-t "$abi"); done
# cargo-ndk leaves a newer library in the output alone, so a debug build would outlive a later release build.
for abi in "${abis[@]}"; do rm -rf "${out:?}/jniLibs/$abi"; done
cargo ndk "${targets[@]}" --platform 26 -o "$out/jniLibs" build -p mobile-ffi --lib ${cargo_profile[@]+"${cargo_profile[@]}"}

# Library mode reads the interface from a built library (the host build has the same metadata) and
# crates/mobile-ffi/uniffi.toml from the crate.
cargo build -p mobile-ffi --lib ${cargo_profile[@]+"${cargo_profile[@]}"}
host_lib="$root/target/$profile/libtgd_mobile_ffi.dylib"
[[ -f "$host_lib" ]] || host_lib="$root/target/$profile/libtgd_mobile_ffi.so"
rm -rf "$out/kotlin"
cargo run -q -p mobile-ffi --features bindgen --bin uniffi-bindgen -- \
  generate --library "$host_lib" --language kotlin --no-format --out-dir "$out/kotlin"
echo "mobile-ffi: ${abis[*]} ($profile) and Kotlin bindings in $out"
