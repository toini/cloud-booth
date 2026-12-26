# Features and the tests that cover them

Every feature of Cloud Booth, by device, with the spec that proves it. This is the checklist for a release: a new
feature adds its row and its test in the same PR, and `none` is a gap, not an excuse.
`tests/e2e/check-features.mjs` (run by CI) fails when a spec named here does not exist, or an existing one is not named.

How to read a cell:

- A name is a spec: `player` is `tests/e2e/player.spec.ts`, `android/smoke` is `tests/e2e/android/smoke.spec.ts`.
- `none`: the device has the feature and no end-to-end test covers it.
- `–`: the device does not have the feature.
- `(known to fail)`: the test is there and marked `test.fail()`, because the app has the bug. The fix removes the mark: with it
  still there, a passing test fails the run.
- The phone, tablet and TV run the web's pages, but playback, storage, sign-in and Back are Android's own. A web spec
  therefore proves the pages, never the app: a web spec's name is not repeated in the device columns.

How the tests run:

- **Web:** Playwright in Chromium, with Google mocked (`playwright.config.ts`, `playwright.auth.config.ts`, `playwright.remote.config.ts`,
  `playwright.spotify.config.ts`). Tracks play through the DJ engine; the project `audio-element` repeats the playback specs on `<audio>`,
  which Safari, iPhones and iPads use. No spec runs on a real iPhone.
- **Phone, tablet, TV:** Playwright drives the installed app's WebView on an emulator, and adb reads what the system sees
  (`playwright.android.config.ts`). "Plays" means the mixer takes the app's frames at real time, the output is not
  silent, and the media session's position advances (`expectAudible`).
  The TV runs the same specs, with clicks, and `android/tv` with nothing but the remote's keys.
- **Car:** `android/car`. The car's own media app shows our library, so adb reads and taps its screen (`android/car.ts`);
  "plays" means the same as above.

## Sign-in and session

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Sign in with Google (code popup) | `auth-session` | – | – | – | – |
| Sign in by pairing: code, QR, approval, then the collection opens | `auth-session` (the approve page) | `android/pairing` | `android/pairing` | `android/pairing` | `android/car` |
| Development sign-in (debug builds) | – | `android/smoke` | `android/smoke` | `android/smoke` | `android/car` |
| Sign out: stops the music, forgets the session (in the car: no empty player bar) | `auth-session` | `android/smoke` | `android/smoke` | `android/smoke` | `android/car` |
| The session renews by itself during playback | `auth-session`, `token-expiry` | `android/session` | `android/session` | `android/session` | `android/car` |
| An expired or revoked session asks to sign in again, and resumes | `auth-session`, `token-expiry`, `app` | `android/session` | `android/session` | `android/session` | `android/car` |

## Collection and playlists

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Folders and playlists from the NML | `app` | `android/smoke` | `android/smoke` | `android/smoke` | `android/car` |
| Choosing among several `collection.nml` files | `app` | `android/library` | `android/library` | `android/library` | none |
| Readable errors when Drive or a track fails | `app` | `android/library`, `android/playback` | `android/library`, `android/playback` | `android/library`, `android/playback` | `android/car` |
| Collection and file index cached and refreshed | `perf`, `app` | `android/library` | `android/library` | `android/library` | `android/car` (cached) |
| First start with a large library within its time budget | `perf` | `android/large-library` | `android/large-library` | `android/large-library` | `android/car` |
| Playlist table: every entry, unresolved ones marked | `app`, `unresolved-entries`, `duplicate-rows` | `android/smoke` (rows only) | `android/smoke` (rows only) | `android/smoke` (rows only) | – |
| Columns: Rating, Release, BPM, colour, Comment 2, added | `app`, `rating-release`, `bpm` | `android/library` | `android/library` | `android/library` | – |
| Column picker, widths and headers | `columns`, `resize`, `header-layout` | `android/library` (picker) | `android/library` (picker) | `android/library` (picker) | – |
| Sorting, remembered per playlist | `sort` | `android/library` | `android/library` | `android/library` | – |
| A recording expands to its set's playlist | `app`, `set-detail-entries` | `android/library` | `android/library` | `android/library` | – |
| Sidebar: docked or drawer, folders remembered | `sidebar-layout`, `remember` | `android/library` | `android/library` | `android/library` | – |
| Browse tree: Sets, Playlists, Recent | – | – | – | – | `android/car` |
| Search page: tracks and playlists by name and metadata, a track plays, a playlist opens | `search` | `android/search` | `android/search` | `android/search` | – |
| Search in the car, typed: tracks by metadata, playlists, 6,000 tracks | – | – | – | – | `android/car` |
| Play by voice: a playlist, a track, nothing found (no assistant on the emulator: a debug build sends its request) | – | – | – | – | `android/car` |

## Playback

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Play and pause a track | `app`, `player` | `android/smoke` | `android/smoke` | `android/smoke` | `android/car` |
| Seek | `prefetch` | `android/playback` | `android/playback` | `android/playback` | `android/car` |
| Seeking far ahead in a long MP3 does not download what it skips | none | `android/playback` | `android/playback` | `android/playback` | `android/car` |
| Next and previous | `gig-preview`, `duplicate-rows` | `android/playback`, `android/system` | `android/playback`, `android/system` | `android/playback`, `android/system` | `android/car` (next) |
| Continuous play | `gig-preview` | `android/playback` | `android/playback` | `android/playback` | `android/car` |
| Gapless hand-over | `gapless`, `dj-engine` | `android/playback` | `android/playback` | `android/playback` | `android/car` |
| Mixing on the beat between two tracks with a beatgrid (preview set) | `dj-engine` | `android/playback` | `android/playback` | `android/playback` | – (`android/car`: no mix) |
| Preview set (load cue to exit loop) | `gig-preview`, `dj-engine` | `android/playback` (load cue) | `android/playback` (load cue) | `android/playback` (load cue) | – |
| WAV, MP3, FLAC, AAC and AIFF files play | `gig-preview` (WAV, one refused file) | `android/playback` (WAV, MP3, FLAC) | `android/playback` (WAV, MP3, FLAC) | `android/playback` (WAV, MP3, FLAC) | `android/car` (WAV, MP3) |
| Waveform of an uncompressed file | `player`, `waveform-sampling` | `android/playback` | `android/playback` | `android/playback` | – |
| Waveform of a compressed file | `gig-preview` | `android/playback` | `android/playback` | `android/playback` | – |
| Cue markers and preview range on the waveform | `gig-preview` | `android/playback` | `android/playback` | `android/playback` | – |
| Tempo, key lock and EQ (DJ engine) | `mixer` | – | – | – | – |
| Prefetch: plays on through a network drop | `prefetch`, `dj-engine` | `android/library` | `android/library` | none | `android/car` |
| The last track comes back after a restart | `remember` | `android/library`, `android/playback` | `android/library`, `android/playback` | `android/library`, `android/playback` | – |
| The player bar stays while browsing | `player` | `android/library` | `android/library` | `android/library` | – |
| No empty player bar when the car starts, before anything plays | – | – | – | – | `android/car` |

## The device's own

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Title and position in the system's media controls | – | `android/smoke` | `android/smoke` | `android/smoke` | `android/car` |
| Media buttons and lock screen: play, pause, next, previous | `media-session` | `android/system` (media keys) | `android/system` (media keys) | `android/system` (media keys) | `android/car` |
| Plays on with the screen off or the app in the background | – | `android/system` | `android/system` | `android/system` | `android/car` |
| Swiped from Recents: playing goes on, paused stops | – | `android/system` | `android/system` | `android/system` | – |
| The app starts again while it is running | – | `android/system` | `android/system` | `android/system` | – |
| Rotation, split screen and window resize keep the page and the music | – | `android/system` (rotation, resize) | `android/system` (rotation, resize) | – | – |
| Back goes to the previous page, then leaves the app | – | `android/system` | `android/system` | `android/system`, `android/tv` | none |
| System font size | – | `android/system` | `android/system` | `android/system` | – |
| D-pad navigation and focus | – | – | – | `android/tv` | – |
| Layout on this screen size | `sidebar-layout`, `header-layout`, `device-screenshots`, `screenshots` | `android/layout` | `android/layout` | `android/layout`, `android/tv` (overscan margin) | none |
| Calls itself Cloud Booth: header, drawer, sign-in page, page titles | `app-name` | `android/layout`, `android/smoke` | `android/layout`, `android/smoke` | `android/layout`, `android/smoke` | `android/car` (error message) |

## Discover and crates

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Seeds, search, Listen queue, verdicts, shortlist | `discover` | `android/discover` (refresh, queue, like) | `android/discover` (refresh, queue, like) | `android/discover` (refresh, queue, like) | – |
| Previews play | `discover-play` | `android/discover` | `android/discover` | `android/discover` | – |
| Decisions saved to Drive and read back | `discover` | `android/discover` | `android/discover` | `android/discover` | – |
| Crates: lists, find, paste, buy links, verdicts | `crates` | `android/crates` (find, play, like) | `android/crates` (find, play, like) | `android/crates` (find, play, like) | – |
| A store page opens in the system's browser | `crates` | `android/crates` | `android/crates` | none | – |

## Spotify

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Connect, disconnect, and nothing Spotify sent is stored | `spotify` | `android/spotify` | `android/spotify` | – | – |
| Connected in one browser: shown in another and in the app, not to another account. Disconnected: gone in both | `spotify` | `android/spotify` | `android/spotify` | – | – |
| Playlists and liked tracks listed, each track opens in Spotify | `spotify` | `android/spotify` | `android/spotify` | – | – |
| Refusals, quota, an ended connection and an unreachable store say so | `spotify` | none | none | – | – |
| Nothing of Spotify shows without a client on the server, or on a TV or in a car | `spotify-off` | none | none | `android/spotify` | none |

## Other devices

| Feature | Web | Phone | Tablet | TV | Car |
|---|---|---|---|---|---|
| Remote control: see and drive another device | `remote` | `android/remote` | `android/remote` | `android/remote` | – |
| Remote control: be seen and driven by another device | `remote` | `android/remote` | `android/remote` | `android/remote` | – |
| Cast to a TV | `cast` | – | – | – | – |
