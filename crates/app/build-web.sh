#!/bin/sh
# Builds the web app into target/dx/app/<release|debug>/web/public, the
# STATIC_DIR that crates/server serves. `build-web.sh` builds release,
# `build-web.sh debug` a debug build.
#
# The JS glue (crates/app/js) is copied in afterwards, byte for byte, rather
# than put in dx's public_dir: dx 0.7 runs every .js there through esbuild
# --bundle --minify, which inlines prefetch.js into player.js and waveform.js
# and so gives each its own copy of the download cache. The modules must stay
# separate files at their own URLs, as the e2e suite imports them. A bare
# `dx build` or `dx serve` therefore lacks them: sign-in and playback fail.
set -eu
cd "$(dirname "$0")/../.."
profile="${1:-release}"
case "$profile" in
    release) dx build --package app --platform web --release ;;
    debug) dx build --package app --platform web ;;
    *) echo "usage: $0 [release|debug]" >&2; exit 2 ;;
esac
cp -R crates/app/js/. "target/dx/app/$profile/web/public/"

# The DJ engine (crates/dj-web) for js/dj: one WASM module, run by the decode
# worker and the audio worklet. Always release: the engine renders on the audio
# thread, where unoptimised WSOLA would glitch. Needs the wasm-bindgen CLI at
# the version Cargo.lock pins (CI installs it).
cargo build --package tgd-dj-web --target wasm32-unknown-unknown --release --locked
wasm-bindgen --target web --no-typescript \
    --out-dir "target/dx/app/$profile/web/public/dj" \
    target/wasm32-unknown-unknown/release/tgd_dj_web.wasm
