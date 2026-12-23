# Vendored tao 0.34.8, patched so Android never drops a wake

tao's Android event loop read the messages sent to it (`EventLoopProxy::send_event`) only when `ALooper_pollAll`
reported a wake. When a lifecycle event (start, resume, focus) and a message land in the same poll, `ALooper` reports
only the lifecycle event, so the message waits for the next wake. At start that message is the page's "initialize":
without it nothing is drawn and nothing wakes the loop again, and the app stays a white page.

This copy looks for messages on every pass (`src/platform_impl/android/mod.rs`), the same change as
[tauri-apps/tao#1304](https://github.com/tauri-apps/tao/pull/1304). `examples/` is left out, and so are their entries
in `Cargo.toml`. `src/lib.rs` allows all lints, which Cargo does by itself only for downloaded crates. Nothing else differs.

Wired through `[patch.crates-io]` in the workspace `Cargo.toml`. Dioxus 0.7 needs tao 0.34 and the fix came later, so
drop this folder once Dioxus uses a tao with it. To see the patch: `diff -r patches/tao ~/.cargo/registry/src/*/tao-0.34.8`.
To see the bug: sleep for 4 s on `Event::Resumed` in `android::launch`'s event handler; without the patch every start is blank.
