# Rust everywhere: axum server, Dioxus UI, one Android media service for phone, TV and car

Date: 2026-12-20

## Status

**Accepted** 2026-12-20. Toni chose the direction that day: Dioxus for every UI, with the native car app distributed through his
existing Play Console account. Implemented in phases on `toini/rustify` and the PRs stacked on it. Cutover steps 1–3 of
"Strangler" done 2026-12-20: prod serves the Rust server, revision `traktor-google-drive-00058-zoj`; the .NET revision
`traktor-google-drive-00056-4h2` stays in Cloud Run as a rollback target. Step 4 (the .NET projects deleted) done the same day.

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

## Implementation notes (2026-12-20, the Android app "Cloud Booth")

The phone, tablet and Google TV build of `crates/app` is `io.github.toini.cloudbooth`, labelled "Cloud Booth"
(the car app is `io.github.toini.cloudbooth.car`). `crates/app/build-android.sh` builds one universal APK. What the
build taught us, beyond the spike:

- **The web UI does not run on Android as is.** It calls the browser through wasm-bindgen and `web-sys` (the JS glue,
  `fetch`, storage, history), more than 100 call sites in the services. Those compile for Android and panic at run time,
  because on Android the Rust runs natively and the WebView only renders. So `crates/app/src/android/` is its own small
  Dioxus UI behind `cfg(target_os = "android")`: the library as the media service's browse tree, a player bar, the
  development sign-in. It reaches Kotlin only through `MediaBridge`. Bringing the web pages over means putting the
  services behind a platform seam first; that is follow-up work, not done here.
- **`MediaBridge::new()` from manganis cannot find the class.** It calls JNI `FindClass` on the thread Dioxus runs on, a
  native thread whose class loader is the system one, and the uncaught `ClassNotFoundException` kills the app. (The spike
  did not hit this; why is not known.) `bridge.rs` loads the class through the activity's class loader and wraps the
  object with `MediaBridge::from_global_ref`.
- **The plugin path is relative to the crate**, not the workspace: `#[manganis::ffi("../../android/media")]`. The macro
  joins it to `CARGO_MANIFEST_DIR`, both for the namespace lookup and for the folder dx copies.
- **dx copies `android/media` as is**, `generated/` included, into `plugins/mediabridge` of its Gradle project. The module's
  `buildRustFfi` task finds no repo there and skips itself, so `build-android.sh` runs `scripts/build-mobile-ffi.sh` first.
- **One dx build per ABI, one Gradle project.** Each `dx build --target <triple>` replaces only its own `jniLibs/<abi>`, so
  three builds in a row leave all three ABIs, and the last Gradle run packs them. dx builds a release APK only with a
  signing config; without one it is Gradle's debug variant even for `--release` (debuggable, so the development sign-in
  shows).
- **dx's manifest template** names the app after the crate ("App") and allows plain HTTP only to 127.0.0.1, which also
  binds ExoPlayer. `Dioxus.toml [application] android_manifest` points at `crates/app/android/AndroidManifest.xml`, which
  sets the label and uses `android/media`'s `tgd_network_security_config` (plain HTTP to 127.0.0.1, localhost and 10.0.2.2
  only).
- **Back** on Android 16 with `targetSdk` 36 goes through the predictive-back dispatcher, not `onKeyDown`, so WryActivity's
  "WebView history back" never runs. `MediaBridge.setBackEnabled` registers an `OnBackPressedCallback` that raises a
  `tgd-back` event in the page while the UI is below its top level.
- **Edge to edge**: Android 15+ draws under the status and navigation bars and the WebView gets no insets, so
  `MediaBridge` pads the content view by the system bars and the keyboard (adjustResize no longer shrinks the WebView, so
  the keyboard covered the focused field).
- **TV**: the D-pad moves the focus between `.nav-item` buttons by geometry (`src/android/nav.js`); the remote's centre key
  clicks. Media keys reach the Media3 session without help.
- The JNA aar brings `libjnidispatch.so` for `armeabi`, `mips`, `mips64` and `x86` too, which made the APK claim those ABIs.
  `android/media` unpacks the aar (`unpackJna`) and keeps only `arm64-v8a`, `armeabi-v7a` and `x86_64`.
- **The app's process ends with its activity.** When the activity is destroyed, tao's event loop gets `Destroyed`,
  dioxus-desktop exits the loop, and tao calls `process::exit(0)`. That happens when the task is swiped from Recents,
  on Back at the top level, and when the system drops the activity. With the media service in the same process,
  playback stopped each time. So in the phone/TV app the `PlaybackService` runs in a process of its own (`:playback`,
  set in `crates/app/android/AndroidManifest.xml`; the car app keeps one process). The credentials and the Rust client
  live only there. `MediaBridge` browses through a `MediaBrowser` and signs in and out with the service's custom
  session commands, which only the app's own uid may send. A new sign-in flow on the phone/TV must go through
  those commands too, never write `CredentialStore` from the UI process. `onTaskRemoved` plays on while playing and
  stops the service when paused (`TaskRemovedTest`).
- **A start could stay a white page** (2026-12-23). tao read its messages only when `ALooper` reported a wake, and `ALooper` reports
  only the lifecycle event when both land in one poll. The page's "initialize" then waited for a wake that never came. We vendor
  tao 0.34.8 with upstream's fix (`patches/tao`, see its `PATCHED.md`), because Dioxus 0.7 can't use the version that has it.
- **Configuration changes stay in the activity.** Re-creating the activity would end the process (above). The
  manifest's `configChanges` lists every change Android can report, so rotation, density and font size during playback
  keep the UI and the playback. When the system drops the activity anyway ("Don't keep activities", or the process is
  killed in the background), playback goes on in `:playback`; the new activity reconnects and gets its place in the
  tree back from the activity's saved state (`MediaBridge.saveUiState`, a `SavedStateRegistry` provider).
- **Font size**: the WebView takes the system font size as its text zoom only when it is created. `MediaBridge` sets
  `textZoom` from `fontScale` at start and on every configuration change, so a live change applies too.
- **Tablet**: the sidebar layout starts at 720 CSS px, so a Tab S11 (about 800 CSS px wide in portrait) gets it either way up.
  On a phone, where the sidebar is hidden, the top level ends with a Sign out row.
- `scripts/build-mobile-ffi.sh` empties each ABI's `jniLibs` folder first: cargo-ndk keeps a newer library already there,
  so a Gradle debug build of `android/media` left debug libraries in a later release APK (100 MB instead of 45 MB).
- The Google TV emulator (API 34) shows only its "Set up Google TV" card without a Google account, so the banner was checked
  with `aapt dump badging` (`leanback-launchable-activity`, `banner=`) rather than on the home screen.
- Checked on a Sony BRAVIA 4K AE2 (Android TV 14, 32-bit `armeabi-v7a` only): the library under D-pad focus, playback, the
  media key, Back and the leanback launcher entry all work, with no native-library errors.

## Amendment 2026-12-20: audio processing moves into Rust

[ADR 20261220-83](20261220-83-rust-dj-engine.md) amends §3 for the web player. `player.js` stays JS and stays the one player API, but
after the Dioxus cutover it plays Drive tracks through `crates/dj-engine` (a WASM worker that decodes and an `AudioWorklet` that mixes)
instead of always through `<audio>`. Cast, Discover store streams and browsers where the engine fails to start keep `<audio>`.

## Amendment 2026-12-20: distribution through Google Play

Decision 7's sideloading of the phone, tablet and TV build is replaced by the Play internal testing track
([20261220-91](20261220-91-ota-updates.md)). Both packages are built, signed with the upload key and uploaded on every merge
to `master`. `adb install` stays for debug builds.

## Amendment 2026-12-20: the platform seam, so the web pages run on Android

The implementation notes above left the Android app with a small UI of its own, because the web services call the browser.
Toni asked for the full Cloud Booth UI on the phone, tablet and TV, so the services now reach the browser or the device through one seam,
and the Android build renders the web's own pages (`crate::App`).

- **`crates/app/src/platform/`** has one API with two implementations, chosen at compile time: `web.rs` (`target_arch = "wasm32"`, the
  web build's own code moved there unchanged) and `native.rs` (every other target: Android, and the host where `cargo test` runs).
  It covers spawning tasks, `localStorage`/`sessionStorage`, logging, the clock, timers, HTTP, history, the bytes cache, the clipboard,
  focus and title. The call sites keep their names (`browser::local_get`, `http::get`, `router::navigate`).
- **Compile-time, not run-time.** `web-sys`, `js-sys` and `wasm-bindgen` are now wasm32-only dependencies. A browser call that bypasses the
  seam fails to build for Android, so it never reaches a device as a panic. We chose functions picked by `cfg` over trait objects:
  there is one implementation per build, and the web build's code and behaviour stay byte for byte as they were.
- **Native implementations.** Storage is a map loaded from `local-storage.json` in the app's files folder and written through on each
  change. The WebView's own `localStorage` does not survive an app restart. HTTP is reqwest with rustls on the tokio runtime that
  dioxus-desktop starts. Relative URLs resolve against the server the device signed in to, and Drive API URLs go to the development Drive
  stand-in when the sign-in named one. History is a stack in memory: a script takes over the WebView's link clicks, and Android's Back pops
  the stack (`MediaBridge.setBackEnabled`). The DOM is reached through `document::eval`. The access token comes from the media service's
  credential store (`MediaBridge.accessToken`).
- **Event handlers run on the UI thread.** On Android, dioxus-desktop calls event handlers on the WebView's request thread, under a
  lock, while renders and tasks run on the event-loop thread. The services keep their state in `thread_local!`, so a handler that
  touched it read and wrote a second, empty copy: the pause button saw a stopped player. Every handler that reaches a service is
  therefore wrapped in `platform::on_ui`, which is the handler itself on the web and on Android hands a call from another thread to a
  task on the UI thread. Each service's state accessor carries a tripwire (`platform::check_ui_thread`) that logs
  `[thread] … touched off the UI thread` once on Android when a handler was missed. We chose the wrapper over moving the state into
  `Sync` statics, which the `Rc` values in it and the ban on `unsafe` rule out, and over patching dioxus-desktop to send events to the
  event-loop thread, because the WebView needs the answer (`preventDefault`) synchronously.
- **The shared pages get the server and a token from the media service.** The service runs in its own `:playback` process and
  keeps the only copy of the credentials. The pages ask it with two more custom session commands: `ENVIRONMENT` (server and Drive
  base) and `ACCESS_TOKEN`. Only this app's own controllers (same uid) may send them, as with the sign-in commands. What the activity's
  saved state keeps is now the page's route, not the place in the browse tree: `router::replace` brings it back on restart.
- **The remote hub on Android** is a tokio-tungstenite WebSocket, with the same frames and reconnection as the browser's. A native
  client can set headers, so the ticket goes in `Authorization` rather than the URL. The server's same-origin checks (ticket and hub)
  are a browser's defence, and this app is the server's own client, so those two calls send `Origin: <server origin>`
  (`platform::native::server_origin`). Its other calls don't: `/api/spotify/*` takes a caller with an `Origin` for a browser.
- **The player's output is a seam of its own** (`services/audio.rs`). On the web it is `player.js`, unchanged. On Android it is the Media3
  `PlaybackService`: `PlayerService` (queue, continuous play, gig preview) stays the same Rust, and the output queues Drive files as
  `file|<fileId>` media ids (`MediaBridge.playFiles`), with the next one always queued in the service (`setNext`), so Next works from a
  headset and the lock screen (since 2026-12-22). That way playback also goes on with the screen off. When neither continuous play nor
  gig preview is on, the next one is marked `waits` and the service stops before it; only Next goes on to it. The bridge has no callbacks, so a poller reads the service
  four times a second and raises the events `player.js` raised.
- **One activity per process** (added 2026-12-22, after a crash on a Tab S11). tao aborts when Android creates a second activity in a
  live process, and ends the process when the first is destroyed. Android does both: a relaunch that clears the task makes the new
  activity before it destroys the old one, and a configuration change that no manifest can list (a system overlay) makes the activity
  again. `OneActivityApp` (the application class, in `android/media`) catches both before the native side runs, and `RestartActivity`,
  in a process of its own, starts the activity in a fresh process, on the same page when it was made again. Releasing
  `ndk_context` ourselves was not enough, because the process still exits with the old activity.
  Since 2026-12-23 the app ends its process itself, two seconds after tao's event loop: tao's `exit` runs the exit handlers, which took
  the graphics driver down under threads that still drew, and that aborted. The two seconds let the media service of a paused app stop.
- **A page that starts joins what the service plays** (`audio::adopt`). It used to load its remembered track, paused, over it, which
  stopped the music after every restart of the UI.
- **What stays web-only for now.** Cast: the Web Sender SDK does not run in a WebView, so the Cast button does not show and the system
  output switcher covers it. SoundCloud previews in the crate page (`soundcloud-widget.js`).
- **Waveforms on Android.** A WAV's peaks come from `tgd-core::peaks` over range reads, as `waveform.js` takes them over the network (80
  windows of 32 KB, four at a time). Any other file (MP3, M4A, FLAC, AIFF) is decoded at the same 80 points by the DJ engine's decoder
  (`services/sampled_peaks.rs`, since 2026-12-22): four worker threads ask the page's task for 64 KB blocks, because the token lives there,
  and jump with `Decoder::seek_near`, which may land a little off. An exact seek reads a variable bit rate MP3 up to the target. For a
  one-hour file this reads 2 to 6% of an MP3, 3 to 5% of an M4A and 8 to 14% of a FLAC. The picture is kept in the seam's cache.
  A FLAC over 5 MB goes another way (same day, after a six-minute one took over 75 seconds): it has no index, so the decoder searched for
  each point with several reads one after another. Now 15 reads spread over the file map time to bytes, and each point is one read of 64 KB
  (more when the frames are long) decoded by itself behind a copy of the header, read again if it fell outside its bar.
- **Bandcamp previews play in the media service** (added 2026-12-22). The page queues one as `file|<id>` with the server's preview route;
  the service asks that route with its Bearer token, gets the CDN address, and the DJ engine reads it in ranges as it reads the cast
  relay. The address is signed: it is never logged or kept. The server that knows Bearer on that route must be live before the app that
  needs it.
- **Sign-in on Android** is the `/login` page in `src/android/sign_in.rs`, styled as the web's login card: pairing from a signed-in
  browser (ADR 20261220-52, amendment 2026-12-21) with its code and QR code, plus the development sign-in in debug builds.

## Amendment 2026-12-22: the media library is loaded in parallel and kept on the device

On a real Drive, `mobile-ffi`'s `load_library` took about a minute at every start (Tab S11, build 0.270.0). It listed the audio files,
listed the folders, found the collection and downloaded it, one request after another, up to three times at once when the car asked for
several lists, and kept nothing. The phone, tablet and TV pages no longer use it (they load like the web app, whose cached
collection and file index live in the platform seam's file cache); the media service does, for the car and other media browsers.

- **What does not depend on each other runs at once:** the audio files, the folders, and finding and downloading the collection.
- **A listing is split by date** (`drive_query::split_by_date`, for the pages too). Its pages come in order, because each needs the token
  of the one before; its parts, by `modifiedTime`, are read at the same time. When Drive answers with a rate limit, the request waits and
  is tried again up to three times.
- **A playlist does not wait for the file index** (the pages, web and Android). On a Tab S11's first start the index took 51 s for 6,054
  audio files and 6,238 folders, and opening a playlist waited for it, 31 to 41 s. Now a playlist waits 0.6 s for the index, which is
  enough when the device has it stored, and otherwise asks Drive for its own files by name while the index goes on being built.
- **One load at a time** in `TgdRepository`.
- **The device keeps the parsed library** (`LibraryStore`: `library.json` in the app's private files, out of backups, versioned). A start
  shows it at once and reads Drive again in the background; browsers are told when it changed. An unreadable or older copy is a miss.
- **A sign-out, or a sign-in as someone else, deletes it**, and a load still running then keeps nothing. The pages' file cache and
  in-memory collection are cleared at sign-out too; before, they stayed.
- **The log says how long each step took** (`TgdLibrary` in logcat): step names, milliseconds and counts, never a name or an id.

Against a fake Drive with the same number of files and 7 s per listing page (what 51 s works out to), an Android emulator had a playlist
playable 1.3 s after the tap and the index ready after 15 s. How Drive itself answers that many listings at once is not measured yet.

Rejected: keeping only the Drive file index and asking Drive for changes, as the pages do. It saves the listing but still needs the
collection before anything shows, and the car's tree is small enough to keep whole.

## Amendment 2026-12-24: the car searches with the shared index

The car's typed and voice search matched title, artist and album in Kotlin, over the playlists' tracks only. It now asks the search
box's index (`crates/core/src/search.rs`) through `mobile-ffi`'s `LibrarySearch`.

- **What a search looks at is a second file on the device** (`search.json`, next to `library.json`, with the same rules: private, out of
  backups, versioned, deleted at sign-out). It holds every playable track with its label, comments, file name, stars and year, and which
  playlists hold it.
- **A start does not read it.** The first search does, and builds the index. An app updated from before it has no such file: its first
  search waits for the refresh every start makes.
- **Voice requests** are interpreted in core (`Index::spoken`), with a table test.

On car emulators with 6,000 made-up tracks the first search after a restart was ready in 15 to 29 ms, and a search took at most 14 ms.

Rejected: the extra fields in `library.json`. Every start would read them, a track is in it once per playlist entry, and the new version
would make the first start after the update wait for Drive. Also rejected: indexing the media library as it was, which lacks the tracks
in no playlist and most of the metadata.
