#!/bin/sh
# Builds the web app into target/dx/app/release/web/public, the STATIC_DIR
# that crates/server serves.
#
# The JS glue (crates/app/js) is copied in afterwards, byte for byte, rather
# than put in dx's public_dir: dx 0.7 runs every .js there through esbuild
# --bundle --minify, which inlines prefetch.js into player.js and waveform.js
# and so gives each its own copy of the download cache. The modules must stay
# separate files at their own URLs, as the e2e suite imports them.
set -eu
cd "$(dirname "$0")/../.."
dx build --package app --platform web --release
cp -R crates/app/js/. target/dx/app/release/web/public/
