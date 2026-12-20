//! `cargo run -p mobile-ffi --features bindgen --bin uniffi-bindgen -- generate --library <lib> --language kotlin`.
//! Used by `scripts/build-mobile-ffi.sh`. Outside `src/` so the library build never sees it.

fn main() {
    uniffi::uniffi_bindgen_main();
}
