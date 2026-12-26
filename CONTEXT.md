# Domain terms

Use these words in code, specs and the UI, with these meanings.

- **Collection**: Traktor's `collection.nml`, read from the signed-in person's Google Drive. It holds every track and playlist.
- **Track**: a `COLLECTION/ENTRY` in the NML. Its audio file is resolved to a Drive file id by path.
- **Set**: a recorded DJ set, a playlist named like `Z17.1 Psytech 2024-03-17` (`SetName`). It has entries and usually a recording.
- **Entry**: one row of a set or playlist, pointing at a track. An **unresolved entry** points at a track with no Drive file.
- **Search**: finding tracks and playlists in the loaded collection from one typed or spoken query, on the device. A **filter** in it narrows one
  field: `artist:`, `bpm:120-128`, `key:8a`.
- **Cue markers**: Traktor's cue points on a track (`CueMarkers`), drawn on the waveform.
- **Gig preview**: playing a set's tracks back to back with cue-aware gaps ([ADR 20261018-47](docs/decisions/20261018-47-waveform-cue-markers-gig-preview.md)).
- **Beatgrid**: a track's tempo (`TEMPO BPM`) and its anchor, the grid cue (`CUE_V2 TYPE="4"`) on a downbeat. Beats fall at equal spacing on
  both sides of it.
- **Deck**: one track loaded in the DJ engine, with its own tempo, key lock and EQ. The engine has two ([ADR 20261220-83](docs/decisions/20261220-83-rust-dj-engine.md)).
- **Transition**: how one track hands over to the next: **gapless** (the next starts on the frame after the last ends), **crossfade**, or
  **beat-matched** (the incoming track plays at the outgoing tempo and enters on the same beat of the bar, then **glides** back to its own tempo).
- **Engine path**: the web player playing a Drive track through the DJ engine (a decode worker and an `AudioWorklet`, `crates/dj-web`)
  instead of an `<audio>` element. The default, except in Safari and on an iPhone or iPad; `localStorage` `player:engine` = `on` or `off` overrides it.
  Cast, Discover's store streams and files the engine cannot open stay on the **`<audio>` path** ([ADR 20261220-83](docs/decisions/20261220-83-rust-dj-engine.md) §4).
- **Carrier**: the silent loop the `<audio>` element plays while the engine path sounds, so the page keeps the media keys and the lock screen.
- **Parked**: the engine path while the browser has suspended a hidden page's audio and `<audio>` plays in its place.
- **Key lock**: a tempo change that keeps the pitch. Without it, tempo changes pitch like a turntable.
- **Peaks**: the waveform's amplitude buckets, computed from the audio bytes (on Android from samples spread over the file) and cached (IndexedDB on the web, the seam's file cache on Android).
- **Prefetch**: downloading the next tracks into memory blobs ahead of time, for gapless playback.
- **Player** and **controller**: in remote control, the one device that plays and the devices that steer it. Devices signed in
  to the same Google account share a **room** ([ADR 20261018-63](docs/decisions/20261018-63-remote-control.md)).
- **Remote ticket**: a 60-second HMAC token that lets a device join its room on the hub.
- **Cast ticket**: an HMAC token in a stream URL, scoped to one Drive file. The server keeps the Google token behind it current, so a device
  with no cookie (a Chromecast receiver, Media3 on Android) can stream ([ADR 20261025-71](docs/decisions/20261025-71-cast-media-tickets.md)).
- **Server session**: the `tgd_session` cookie, the sealed Google refresh token for the web page ([ADR 20261101-38](docs/decisions/20261101-38-server-refresh-token.md)).
- **Device session**: the same sealed refresh token, given to a native app as an opaque Bearer value ([ADR 20261220-52](docs/decisions/20261220-52-device-sessions.md)).
- **Spotify connection**: Spotify's refresh token, sealed and stored by the server for one Google account, so every browser and device
  signed in with it is connected. It lasts 180 days from the sign-in ([ADR 20261222-46](docs/decisions/20261222-46-spotify-playlists.md),
  amendment 2026-12-26). Before that date each browser and device held a **Spotify session** of its own; one that is still there is carried over.
- **Spotify track**: a row of a Spotify playlist or of the liked tracks. Never a **Track**: it opens in Spotify and never reaches the player.
- **Pairing**: how a device signs in: it shows a **pairing code** (`XXXX-XXXX`, ten minutes), a browser signed in on the website approves it at `/pair`, and the device gets a device session around that browser's grant.
- **Discover**: finding new tracks from **seeds** (tracks in the collection) on Bandcamp, Discogs and SoundCloud. Found tracks sit in the
  **queue**, and the ones kept go to the **shortlist** ([ADR 20261025-54](docs/decisions/20261025-54-track-discovery.md)).
- **Crate**: a named list inside a genre, built from store releases and judged with **verdict badges** ([ADR 20261025-54](docs/decisions/20261025-54-track-discovery.md) §13).
- **Polite fetcher**: the server's rate-limited HTTP client for store sites (request spacing and a daily cap).
- **Platform seam**: `crates/app/src/platform/`, the one place the UI asks the browser (web) or the device (Android) for storage, HTTP,
  history, timers and the page; the player's output is `services/audio.rs`. See ADR 20261220-17, amendment "The platform seam".
- **Allowlist**: the Google accounts (by Drive `permissionId`) the server serves. Outside Development, an empty list refuses everyone.
- **Colour scheme**: a set of colour tokens (`crates/app/assets/css/schemes.css`) chosen by one `data-theme` attribute on `<html>`:
  `traktor` (the default), `booth`, `neon`, `night`, `daylight`. Shared by the web and Android apps ([docs/specs/ux-devices.md](docs/specs/ux-devices.md)).
- **Upload key** and **app-signing key**: Play App Signing. We sign uploads with the upload key (Secret Manager); Google re-signs
  what it delivers with its app-signing key ([ADR 20261220-91](docs/decisions/20261220-91-ota-updates.md)).
- **Internal track**: the Play internal testing track both Android apps are released to on every merge to `master`.
