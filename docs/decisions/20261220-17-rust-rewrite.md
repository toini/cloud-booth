# Rust everywhere: axum server, Dioxus UI, one Android media service for phone, TV and car

Date: 2026-12-20

## Status

**Proposed.** Toni chose the direction on 2026-12-20: Dioxus for every UI, with the native car app distributed through his
existing Play Console account. Implemented in phases on `toini/rustify` and the PRs stacked on it. The .NET app keeps serving
prod until the Rust server passes all three Playwright configs (see "Strangler").

## Context

- The app is an ASP.NET host (`TraktorGoogleDrive.Server`) and a Blazor WASM client (`TraktorGoogleDrive`). That is about 18k lines of
  C#/Razor and about 2.8k lines of our own JavaScript in `wwwroot/*.js`, plus vendored Bootstrap and wavesurfer.
- Toni wants the code in Rust, and wants the app on four more screens: a Galaxy S26 phone, a Galaxy Tab S11, a Sony Bravia
  Google TV and a Polestar 2. The Polestar 2 runs Android Automotive OS (AAOS) with Google built in.
- AAOS lets a third-party app run in the car's driving categories only as a *native* media app. The system draws the UI from
  the app's `MediaBrowserService` / Media3 `MediaLibraryService` tree, and a WebView is allowed only for settings and sign-in
  ([AAOS media apps](https://developer.android.com/training/cars/media/automotive-os)).
- A WebView on a phone or TV gives no lock-screen or now-playing controls, no media buttons and no guarantee that playback
  survives the screen turning off. The Google Cast Web Sender SDK does not run inside an Android WebView.
- The Playwright suite in `tests/e2e` drives the real page with Google mocked at the network level. It is the behaviour
  contract, and it imports `player.js` and `waveform.js` directly in about 25 places.

## Options considered

| Option | Cost | What it gives up |
|---|---|---|
| A. Leptos (web) + Tauri 2 (Android) | Two tools: Trunk and Tauri | One codebase for web and mobile |
| **B. Dioxus 0.7 everywhere (chosen)** | Its mobile renderer is younger, and the Gradle project `dx` generates has to host our Kotlin media module (spiked first) | Leptos's maturity on the web |
| C. Leptos (web) + Slint (native Android UI) | Two UIs, and the CSS is not reused | A shared UI |

Every option still needs a Kotlin `MediaLibraryService` for the car, because that is JVM code by Android's design.

## Decision

1. **Cargo workspace at the repo root.**
   - `crates/core`: pure domain logic (NML parsing, models, set matching, discover logic, remote protocol types, WAV/AIFF
     peak computation). It does no I/O and builds for wasm32, native and Android.
   - `crates/server`: axum + tokio + reqwest. Same routes, same cookies, same tickets as the .NET server (`docs/specs/api.md`).
     It also serves the web build.
   - `crates/app`: one Dioxus UI. `dx build --platform web` builds it for Cloud Run and `dx bundle --platform android` for the phone, tablet and TV.
     The layout is responsive for the tablet and switches to a 10-foot, D-pad layout when Android reports `UiMode` TV.
   - `crates/mobile-ffi`: UniFFI bindings over `core` and a small API client, for the Kotlin side.
2. **A plain REST API, not Dioxus server functions.** Native clients and the e2e `page.route` mocks address fixed URLs.
3. **The JS glue that is bound by browser APIs stays JS.** That is `player.js` (gapless playback on two `HTMLAudioElement`s), `prefetch.js`,
   `cast.js` (the Cast SDK only exists in JS), `auth.js` (Google Identity Services), the SoundCloud widget and the wavesurfer drawing in
   `waveform.js`. Rust in WASM would call the same browser APIs through a bridge, so it would gain nothing. Peak computation is byte crunching over
   files up to 256 MB, so it moves to Rust (`core`), where it is several times faster. The small helpers (`remember`, `layout`,
   `table-resize`, `idb-cache`) move to Rust.
4. **SignalR becomes a WebSocket** (`/api/remote/hub`), with the same message set as JSON. There is no maintained SignalR server in
   Rust. See the 2026-12-20 amendment to [20261018-63](20261018-63-remote-control.md).
5. **One Kotlin media module, `android/media`** (Media3 `MediaLibraryService` over `mobile-ffi`). It is used by:
   - the phone, tablet and TV builds of `crates/app`, for playback with the screen off, the system media controls and the TV remote's media keys;
   - `android/automotive`, the Polestar 2 app, which has no UI of its own besides a sign-in activity.
6. **Native clients sign in with a device session**, defined in [20261220-52](20261220-52-device-sessions.md).
7. **Distribution:**
   - Web: Cloud Run, as today.
   - Phone, tablet and TV: sideloaded with `adb install` (the TV over `adb connect`).
   - Polestar 2: the internal testing track of Toni's existing Play Console account. Google does not review that track
     ([distribute](https://developer.android.com/training/cars/distribute)). No public source documents ADB sideloading on a
     production Polestar 2.

## Spike findings (2026-12-20)

On `dioxus-cli` 0.7.12 against an Android 16 (API 36) arm64 emulator: a Dioxus button calls Rust, Rust calls a Kotlin class,
and the Kotlin class binds a `MediaController` to a Media3 `MediaSessionService` declared by the same module. `dumpsys
media_session` lists the session. The fallback is not needed. What it takes:

- **The Kotlin module is a manganis FFI plugin**: `#[manganis::ffi("android/media")] extern "Kotlin" { pub type MediaBridge; pub fn
  ping(this: &MediaBridge, msg: &str) -> String; }`. `dx` copies the folder in as a Gradle submodule. The Kotlin class takes an `Activity`
  in its constructor, and the functions are instance methods.
- **Write the path without a leading `/`.** The macro looks up the module's `namespace` with `Path::join`, and a leading
  slash makes that path absolute. The lookup then fails silently, and the class is looked for in `com.example`.
- **The `<service>` and its permissions go in the module's own `src/main/AndroidManifest.xml`.** Gradle's manifest merger takes them
  in from there. `[android.raw] application` in `Dioxus.toml` is parsed, but 0.7.12's template does not emit it.
- **`Dioxus.toml` needs `compile_sdk = 36` / `target_sdk = 36`**, because Media3 1.8 needs at least 35. The module pins `jvmToolchain(17)` and
  Java 17 compatibility, because the generated app compiles Java at 1.8 otherwise.
- **Google TV with the same APK.** The module's manifest also adds the `LEANBACK_LAUNCHER` intent filter to
  `dev.dioxus.main.MainActivity`, `android:banner` (320×180), and `leanback` / `touchscreen` as not required. Gradle merges all of that
  into the generated app. On the Google TV API 34 emulator (1080p), the app is listed for the TV launcher, D-pad down moves the
  focus ring and centre activates it, all through the same Rust → Kotlin → Media3 path.
- **Dioxus 0.7 compiles only for 64-bit Android.** `manganis` 0.7.10, which Dioxus always pulls in, contains
  `compile_error!("Only 64-bit Android targets are supported")` in `src/android/callback.rs`. The only 64-bit assumption behind it is a
  callback pointer split into two `jlong`s, and on 32-bit the high half is 0. Many Sony Bravia Google TVs run a 32-bit
  (`armeabi-v7a`) userland, so we vendor `manganis` with that one line removed (`patches/manganis`, wired through `[patch.crates-io]`).
  The universal APK then carries `arm64-v8a` and `armeabi-v7a`. The 32-bit half can only be proven on the real TV, because Apple
  Silicon emulators have no 32-bit ARM images. The patch is dropped once upstream supports 32-bit.

## Strangler

The .NET projects stay in the repo and in prod until all three Playwright configs (`playwright.config.ts`,
`playwright.auth.config.ts`, `playwright.remote.config.ts`) pass against `cargo run -p server`. The cutover then goes:

1. Deploy a Cloud Run revision with no traffic.
2. Smoke-test it on its tagged URL.
3. Move traffic to it, keeping the .NET revision for rollback.
4. Delete the .NET projects, `nuget.config` and `publish.sh` in a separate PR.

Spec changes needed only because Blazor was swapped for Dioxus (the Blazor boot wait, `#blazor-error-ui`,
`window.Blazor.navigateTo`) are listed in the PR that makes them.

## Consequences

- One language for the server, the UI and the domain logic. The domain logic is shared by web, Android and the car.
- Two build systems remain on Android: `dx` for the UI library and Gradle for the Kotlin media module and the car app.
- The UI code is ported, not rewritten from scratch, so the DOM classes and ids stay and the CSS in `wwwroot/css` is reused as-is.
- The spike above settled the Kotlin-hosting risk; the stock-Gradle fallback is not needed.

## Amendment 2026-12-20: audio processing moves into Rust

[ADR 20261220-83](20261220-83-rust-dj-engine.md) amends §3 for the web player. `player.js` stays JS and stays the one player API, but
after the Dioxus cutover it plays Drive tracks through `crates/dj-engine` (a WASM worker that decodes and an `AudioWorklet` that mixes)
instead of always through `<audio>`. Cast, Discover store streams and browsers where the engine fails to start keep `<audio>`.
