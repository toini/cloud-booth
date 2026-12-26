# Cloud Booth

Reads a Traktor `collection.nml` from the signed-in person's Google Drive and plays its tracks and recorded sets: on the web, on an
Android phone and tablet, on a Google TV and in a Polestar 2 (Android Automotive OS). Domain terms are in [`CONTEXT.md`](CONTEXT.md).
The direction is [ADR 20261220-17](docs/decisions/20261220-17-rust-rewrite.md): Rust everywhere.

Prod runs the Rust server. The .NET app it replaced is in git history only (last on master at `2aa5de5`); the e2e suite defines
what is correct.

## Layout

| Path | What it is |
|---|---|
| `crates/core` | Pure domain logic: NML parsing, models, search, set matching, discover logic, remote protocol types, Spotify's answers, WAV/AIFF peaks. No I/O; builds for wasm32, native and Android |
| `crates/dj-engine` | The DJ playback engine ([ADR 20261220-83](docs/decisions/20261220-83-rust-dj-engine.md)): decoding, gapless, crossfades, EQ, tempo with key lock and beat-matched transitions. PCM in, PCM out, no I/O; builds for wasm32, native and Android. Android plays through it (`mobile-ffi`'s `DjPlayer`); the web player does on the engine path (`crates/dj-web`). `cargo run --release -p tgd-dj-engine --example bench` measures its CPU on a device |
| `crates/dj-web` | The DJ engine on the web, through wasm-bindgen: `WebDecoder` (symphonia over synchronous range requests to the stream proxy, or the prefetched Blob) for the decode worker, and `WebEngine` for the `AudioWorkletProcessor`. One WASM module for both; `build-web.sh` builds it (always release) with the `wasm-bindgen` CLI into `public/dj/`, next to `js/dj/` (the worker, the worklet and `engine.js`, the page's side). The default player except in Safari and on an iPhone or iPad; `localStorage` `player:engine` = `on` or `off` overrides it ([ADR 20261220-83](docs/decisions/20261220-83-rust-dj-engine.md) §4 and its amendments) |
| `crates/server` | axum server: the Drive and Cast stream proxies, auth (`tgd_session` cookie, device sessions, device pairing), cast and remote tickets, the remote WebSocket hub, discover and crates endpoints, Spotify's sign-in, lists and stored connections (`src/spotify/`, Firestore, [ADR 20261222-46](docs/decisions/20261222-46-spotify-playlists.md)), and static hosting of the web build |
| `crates/app` | Dioxus UI, one codebase for web (WASM) and Android (phone, tablet, TV). `assets/` is its `public_dir` (the old wwwroot CSS and images, served at the root); `js/` holds the JS glue that stays (player, prefetch, cast, auth, SoundCloud widget, wavesurfer, remember, idb-cache, table-resize, and `dj/` for the DJ engine's worker and worklet), copied unprocessed by `build-web.sh` to the URLs the e2e suite imports. `src/platform/` is the platform seam: `web.rs` (the browser) and `native.rs` (Android and the host); the player's output is `services/audio.rs` (`player.js` on the web, Media3 on Android). `src/android/` is the Android app's frame (Cloud Booth, `io.github.toini.cloudbooth`): it starts `android/media`'s `MediaBridge`, then runs the same pages as the web, with its own sign-in page and `shared.css`; `android/AndroidManifest.xml` replaces dx's template |
| `crates/mobile-ffi` | UniFFI bindings over `core` plus an API client (device sign-in and pairing, the collection from Drive, the car's search over `core`'s index, cast-ticket stream URLs), and `DjPlayer`: the DJ engine with ranged reads from the cast relay and one decode thread per item, for Kotlin. The one crate allowed `unsafe` (UniFFI's scaffolding). `scripts/build-mobile-ffi.sh` builds its `.so` for arm64-v8a, armeabi-v7a and x86_64 and its Kotlin bindings into `android/media/generated/` (gitignored) |
| `android/media` | Kotlin Media3 `MediaLibraryService` (browse tree, search, and `EnginePlayer`: a `SimpleBasePlayer` that plays through the DJ engine into an `AudioTrack`, ADR 20261220-83 §5), shared by the phone, TV and car builds. Also the manganis FFI plugin `MediaBridge` for the Dioxus app (sign-in and pairing, the shared pages' environment and access token, `file|<fileId>` queues, playback commands and state, Back, opening store pages), and the TV launcher entry and banner. In that app the service runs in its own `:playback` process, because the UI's process exits with its activity; the UI reaches it only through a `MediaBrowser` and custom session commands. Its `preBuild` runs `scripts/build-mobile-ffi.sh` |
| `scripts/android-release.gradle`, `scripts/fetch-upload-key.sh`, `scripts/play-upload.sh` | Release signing with the Play upload key (from Secret Manager, never in the repo), versionCode from `git rev-list --count HEAD`, and the Play Developer API upload ([ADR 20261220-91](docs/decisions/20261220-91-ota-updates.md)) |
| `scripts/require-suite.sh` | The test gate: says yes only when the `rust` workflow passed on that commit on `master` (its push, or `gh workflow run rust.yml --ref master` when GitHub started no run for the push). `android-release.yml` runs it before the Play upload, and a web deploy before traffic moves (ADR 20261220-91, amendment "the test gate") |
| `.github/workflows/android-release.yml` | Every merge to `master` that touches the apps builds, signs and (once the repository variable `PLAY_UPLOAD` is `true`) uploads both AABs to their Play internal tracks; GCP through Workload Identity Federation |
| `patches/manganis` | manganis 0.7.10 with its 64-bit-only `compile_error!` removed, for 32-bit TVs (`[patch.crates-io]`, see its `PATCHED.md`) |
| `patches/tao` | tao 0.34.8 whose Android event loop never drops a message (without it a start could stay a white page; upstream's fix is in a version Dioxus 0.7 can't use, see its `PATCHED.md`) |
| `android/automotive` | The Polestar 2 (AAOS) media app: no launcher activity, only one screen for signing in and out (the car's settings button opens it). `android/` is one Gradle project (wrapper committed) holding both modules |
| `tests/e2e` | Playwright (plus `fake-google.mjs`, `fake-drive.mjs`, `fake-spotify.mjs` and `fake-firestore.mjs`, dev-only stand-ins for Google's OAuth and Drive APIs, Spotify and the store of Spotify connections, and `google-front.mjs`, which refuses what Google's front end refuses, in front of the server in the Android tests), the behaviour contract, with Google mocked at the network level. Five configs: default, `auth`, `remote`, `spotify`, and `android`, which drives the installed app on an emulator (`android/`: the WebView over its DevTools socket, and adb for the media session, the audio output and the windows) |
| `.github/workflows/rust.yml` | CI on every pull request and on pushes to `master`: fmt, clippy (host, wasm32 for `crates/app` and `crates/dj-web`, aarch64-linux-android for `crates/app`), tests, the web build with the four web Playwright configs under `E2E_SERVER=rust`, the Android Gradle build and `build-android.sh`, then the `android` Playwright config with that APK on a phone, a tablet and a TV emulator, and `android/car.spec.ts` with the car's APK on a car emulator. Pins the Rust toolchain, dx, wasm-bindgen and cargo-ndk versions; the .NET app has no CI |
| `tests/fixtures` | Recorded store pages and API answers. No test calls a real store |
| `docs/decisions/` | ADRs (see `README.md` there for naming and lifecycle) |
| `docs/play-release.md` | The one-time Play Console steps for both apps (our key as the app-signing key, the car's Automotive OS track) and the listing texts |
| `docs/specs/` | Living specs: what the code does **now** (API, remote protocol, UX per device and colour schemes), and [`feature-tests.md`](docs/specs/feature-tests.md): every feature by device and the test that covers it |

Crates and Android modules are added by the phases of the ADR. This table lists them all ahead of time; a path that doesn't exist yet has not been ported.

## Commands

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p app --target wasm32-unknown-unknown -- -D warnings
cargo clippy -p app --target aarch64-linux-android --no-default-features --features mobile -- -D warnings
cargo test --workspace
cargo run -p server                       # serves the API and the web build on :8080 (STATIC_DIR=target/dx/app/release/web/public)
crates/app/build-android.sh [debug|release] [abi …]   # universal APK -> target/android/cloud-booth-<profile>.apk
crates/app/build-web.sh [debug]           # web build into target/dx/app/<release|debug>/web/public, JS glue and the DJ engine's
                                          # WASM (crates/dj-web) included; needs the wasm-bindgen CLI at Cargo.lock's version
                                          # (cargo install wasm-bindgen-cli --version 0.2.130)
                                          # (a bare dx build / dx serve lacks the JS glue: see the script's header)
gcloud builds submit --config cloudbuild.yaml --substitutions=_TAG=$(git rev-parse --short HEAD)
                                          # prod image from Dockerfile plus the release web build (README-cloudrun.md)
cd tests/e2e && npx playwright test       # builds the web app, starts cargo run -p server
                                          # (also with --config playwright.auth.config.ts | playwright.remote.config.ts |
                                          #  playwright.spotify.config.ts;
                                          #  E2E_PORT / AUTH_E2E_PORT / REMOTE_E2E_PORT / SPOTIFY_E2E_PORT move the ports)
ANDROID_SERIAL=emulator-5580 npx playwright test --config playwright.android.config.ts
                                          # in tests/e2e: the app itself, on that emulator (never a real device; its data is cleared).
                                          # ANDROID_APK names the APK (default target/android/cloud-booth-debug.apk), ANDROID_E2E_PORT moves
                                          # the ports: two emulators run side by side with two of each, the ports at least 7 apart.
                                          # The car: ANDROID_DEVICE=car, on a car emulator, with the :automotive APK as ANDROID_APK
scripts/build-mobile-ffi.sh [--release]   # mobile-ffi .so for 3 ABIs + Kotlin bindings (Gradle runs it too)
eval "$(GCLOUD_ACCOUNT=<gmail account> scripts/fetch-upload-key.sh "$(mktemp -d)")"   # upload key, for the two below
crates/app/build-android.sh release       # with the key: signed target/android/cloud-booth-release.{apk,aab}
cd android && ./gradlew -I ../scripts/android-release.gradle :automotive:bundleRelease   # signed car AAB
cd android && ./gradlew :automotive:assembleDebug [-Ptgd.rustProfile=debug]
cd android && ./gradlew :media:testDebugUnitTest
```

Android needs `JAVA_HOME` (JDK 17), `ANDROID_HOME` with NDK 28.2.13676358, `cargo-ndk` and the Rust Android targets. To run the car
app against a local server: `node tests/e2e/fake-drive.mjs` (port 5390), then `cargo run -p server` with `ASPNETCORE_ENVIRONMENT=Development`,
`RemoteAuth__FakeUsers=fixture-access-token=toni`, `RemoteAuth__TicketSecret=<32+ chars>` and
`Drive__FilesEndpoint=http://127.0.0.1:5390/drive/v3/files`. On an AAOS emulator (it runs the UI as user 10):
`adb shell am start --user current -n io.github.toini.cloudbooth.car/dev.tgd.automotive.SignInActivity --es server http://10.0.2.2:8080 --es token fixture-access-token --es drive http://10.0.2.2:5390`,
or pair with `--ez pair true --es server http://10.0.2.2:8080 --es drive http://10.0.2.2:5390` (debug builds export the sign-in screen for this),
send a voice request as an assistant would with `--es say "'play my warm-up playlist'"` (debug builds),
then `adb shell am start --user current -a android.car.intent.action.MEDIA_TEMPLATE --es android.car.intent.extra.MEDIA_COMPONENT io.github.toini.cloudbooth.car/dev.tgd.media.PlaybackService`.

To run the phone/TV app against the same local server: `adb reverse tcp:8080 tcp:8080` and `adb reverse tcp:5390 tcp:5390` (dx restarts
adb, which drops them: set them again after a build), install the APK, then
`adb shell am start -n io.github.toini.cloudbooth/dev.dioxus.main.MainActivity --es server http://127.0.0.1:8080 --es token fixture-access-token --es drive http://127.0.0.1:5390`
(debug APKs only; the sign-in screen takes the same values).

`node` is not on `PATH` by default on this machine (nvm is loaded with `--no-use`):
`export PATH="$HOME/.nvm/versions/node/$(cat ~/.nvm/alias/default)/bin:$PATH"`.

## Conventions

- **ADR before architecture.** A new crate, platform target, data source, store, auth or token change, hosting change or wire
  protocol needs an ADR in `docs/decisions/`, committed in the same PR as the code. Once merged an ADR is append-only:
  later changes go in a dated amendment or a new ADR, and only its Status line is edited. Read the ADRs for an area before changing it.
- **Specs stay true.** A change to routes, data shapes, cookies, tickets or the remote protocol updates `docs/specs/` in the same PR.
- **Done means every doc.** A PR updates every doc it makes untrue: the ADR's amendment or Status, the spec, README.md, this
  file's Layout table and `CONTEXT.md` terms. The PR body names the docs it updated, or says why none apply.
- **The e2e suite is the contract.** Keep the DOM classes, ids and `localStorage`/`sessionStorage` keys the specs use. A change to a spec is
  listed in the PR.
- **A new feature adds its row and its test.** [`docs/specs/feature-tests.md`](docs/specs/feature-tests.md) lists every feature by device
  with the spec that covers it; `node tests/e2e/check-features.mjs` (CI runs it) checks the names. A bug found by hand gets a test that
  fails on the old code.
- **Rust:** edition 2024. `unsafe_code = "forbid"` except in `mobile-ffi`. Clippy `-D warnings`, with pedantic lints on where they help.
  Use `thiserror` for library errors and `anyhow` only in binaries. No `unwrap`/`expect` outside tests and startup config. Use `tracing` for logs.
  Prefer pure functions with table tests next to the code (`#[cfg(test)]`), and inject HTTP clients so tests use fixtures.
- **JS stays where it is bound by browser APIs** (ADR 20261220-17 §3). Don't port `player.js`, `prefetch.js`, `cast.js` or `auth.js` to Rust,
  and don't add new JS where `web-sys` will do. Audio processing is the exception: it goes in `crates/dj-engine`, and `player.js` hosts it
  (ADR 20261220-83 §4).
- **Browser and device calls go through the platform seam** (ADR 20261220-17, amendment "The platform seam"). `web-sys`,
  `js-sys`, `wasm-bindgen` and `crate::js` exist only for `target_arch = "wasm32"`; code outside `src/platform/` that needs
  them carries `#[cfg(target_arch = "wasm32")]` with a native branch next to it, or it does not build for Android. Check both:
  `cargo clippy -p app --target wasm32-unknown-unknown` and `cargo ndk -t arm64-v8a clippy -p app --no-default-features --features mobile`.
  Android-only code (the `MediaBridge` calls) lives in `src/android/` and is reached from `platform/native.rs` and `services/audio.rs`.
  On Android event handlers run on another thread than renders and tasks, so a handler that reaches a service (its `thread_local!`
  state) is wrapped: `onclick: crate::platform::on_ui(move |_| …)`. A `[thread] … touched off the UI thread` line in logcat names a
  handler that was missed. Only a pure signal write, a bare `spawn(…)` or an `async` handler can go unwrapped.
- **Sign-in on Android is pairing** ([ADR 20261220-52](docs/decisions/20261220-52-device-sessions.md), amendment 2026-12-21): the
  device shows a code and a QR code of `/pair?code=…`, a browser signed in on the website approves it, and the device gets a device
  session around that browser's grant. Google refuses `drive.readonly` to new Android OAuth clients while the project is unverified,
  so don't put Google sign-in back on the devices without reading that amendment.
- **Secrets:** never log or print tokens, cookies, tickets, device sessions or `Authorization` headers. Never put a Google token in a URL;
  stream URLs carry a cast ticket. Never commit keystores, `.github_token` or client secrets. Toni's personal Play Console account is
  not written into the repo.
- **Spotify content is never recorded or shown to an AI tool** (Spotify's developer terms IV.4.1, [ADR 20261222-46](docs/decisions/20261222-46-spotify-playlists.md)).
  Tests use made-up data (`fake-spotify.mjs`); check the real account by status codes, or ask its owner to look. A Spotify track never goes to the
  player, the DJ engine, waveforms, Cast or a store.
- **The name is Cloud Booth; some identifiers keep the old one on purpose** ([ADR 20261224-58](docs/decisions/20261224-58-cloud-booth-name.md)):
  the Cloud Run service, its address and image, the key-derivation strings in `cookie.rs` and `cast.rs`, the `tgd` prefixes and the storage keys.
  Renaming one signs people out or breaks installed apps, so read that ADR's list first. "Traktor" names the DJ program and its collection, never this app.
- **Keep context files true:** if a change adds, removes or renames a crate, module, command or convention, update this file and
  `CONTEXT.md` in the same PR. They state current rules only; history lives in git and the ADRs.

## Workflow

- **Work autonomously** (Toni, 2026-12-22): make the reversible decisions yourself, merge your own PR once CI is green, and report what
  you did instead of asking first. Ask Toni only before spending money, creating or sharing credentials, making something public, deleting
  what you didn't create, or accepting terms in Toni's name. This never overrides a permission prompt or an auto-mode block.
- Branches `toini/<type>/<short-description>` from `origin/master`, conventional commits, explicit `git add <paths>`.
- Every change goes through a PR against `master`. CI (`.github/workflows/rust.yml`) must be green; it runs the same commands as above, so a new
  check or tool version goes into both.
- Prod is Cloud Run `traktor-google-drive` in GCP `traktor-toni-2025`, europe-north1 ([README-cloudrun.md](README-cloudrun.md)). A change
  isn't done until it is live there and checked. New revisions start with no traffic (`--no-traffic --tag rust`, image only, never
  `--set-env-vars`) and move traffic only after a smoke test on their tagged URL.
