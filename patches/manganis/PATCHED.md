# Vendored manganis 0.7.10, patched for 32-bit Android

The crates.io `manganis` 0.7.10 that Dioxus 0.7 pulls in refuses to build for 32-bit Android
(`compile_error!("Only 64-bit Android targets are supported")` in `src/android/callback.rs`). Many Sony Bravia
Google TVs run a 32-bit (`armeabi-v7a`) userland, so this copy removes that one line and nothing else. The only
64-bit assumption behind it is a callback pointer split into two `jlong`s; on 32-bit the high half is 0.

Wired through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this folder once upstream supports 32-bit
(ADR 20261220-17, "Spike findings"). To see the patch:
`diff -r patches/manganis ~/.cargo/registry/src/*/manganis-0.7.10`.
