# UX per device: Google TV, tablet, phone

What Cloud Booth looks like on its three target devices, and the colour schemes. Sections marked
**Proposed** are designed but not built: they wait for Toni's go-ahead because they restructure a screen.

## Devices and surfaces

| Device | Panel | CSS viewport (read from the WebView on an emulator of that size) | Input | Viewing |
|---|---|---|---|---|
| Sony BRAVIA 4K AE2 (Google TV 14, API 34, 32-bit `armeabi-v7a`) | UI at 1920×1080, density 320 | **960×540** at DPR 2 | D-pad remote, Back, media keys | sofa, about 3 m |
| Galaxy Tab S11 | 2560×1600, density 320 | **1280×744** landscape, **800×1224** portrait (status and nav bars take the rest) | touch, S Pen, keyboard | arm's length, both ways up |
| Galaxy S26 | 1080×2340, density ~450 (assumed; S24/S25 are 384 dp wide) | **384×650** portrait | one thumb | hand, car mount, DJ booth |

Two surfaces render on these devices:

- **The web app** (`crates/app/src/`): the full app (playlist table, waveform, Discover, crates, cast, remote) in a
  browser. Its layouts are the desktop layout, the docked sidebar from 1000px and the drawer below.
- **The Android app** (`crates/app/src/android/`): the same pages and stylesheets in a WebView, with its own sign-in page,
  playback through the Media3 service, and `shared.css` for what these devices need on top: `.tv` (10-foot) in Android's
  TV UI mode. What the web section below says of a phone or a tablet holds for the app too.

## Shared rules

- **Hit targets** are at least 48 CSS px (`--hit` in `shared.css`) on the TV. On touch screens both surfaces keep the web
  layout's sizes, some of them smaller ("Web app on these devices").
- **Focus and playing never share one look.** Focus is a ring in `--cb-focus` (light on dark schemes) with a small
  lift; what is playing is the accent bar on the row's left edge and the title in `--cb-playing`.
- **A failure is one short sentence** on every Android screen (`Failures.kt`): never an exception's class, detail or stack, which go to the
  log. In the car a missing sign-in comes with a "Sign in" button, while browsing and while playing.
- **Tracks mix only in a preview set,** on the web, phone, tablet and TV. Everywhere else, and always in the car, they follow each
  other without a gap ([ADR 20261220-83](../decisions/20261220-83-rust-dj-engine.md), amendment "one mixing rule on every device").
- **Colours come from scheme tokens** (below); status colours (preview yellow, error red, success green) are not themed.

## Sign-in by pairing

The device shows a pairing code and a QR code of `/pair?code=…` (ADR 20261220-52, amendment 2026-12-21).

The page is the web's login card (`src/android/sign_in.rs`, styles in `shared.css`): the brand, the Sign in button, the
pairing and the status.

- **Portrait (phone, tablet upright):** one column: the code, the QR and the hint under the button.
- **Landscape from 700px (TV, tablet on its side):** the card widens to 46rem and the QR sits beside the code and the
  hint, so the pairing fits on one screen. On the TV it keeps the safe-area margins. The code never wraps.
- **After approval** the device leaves the page at its next poll, before the collection is downloaded. `/music` says
  what the load is doing until it is there ("Reading your Drive…", "Downloading your collection…"). After 75 seconds, or when it
  fails, it offers Retry. The car's sign-in screen closes at approval too, and its media screen shows the loading.
- **Sign-out** deletes what the device kept of the collection, in the pages' cache and in the media service.
  The car then shows the sign-in prompt and no player bar: an emptied queue describes no track to the system (`EmptyQueue.kt`).
  Nor is there a bar before anything has played: an empty queue is idle, not stopped.

## Spotify

Only when the server has a Spotify client ([ADR 20261222-46](../decisions/20261222-46-spotify-playlists.md)); never on the TV or in the car.

- **Sidebar:** a section of its own under the collection's status, headed by Spotify's logo (green, on a black plate, 88px wide): "Connect
  Spotify", or liked tracks, the playlists (the first 500) and "Spotify connection".
- **`/spotify`:** what connecting gives and does not give, the terms, then "Accept and connect" and "Continue to Spotify", which opens a
  browser tab. The page waits and notices the result. Connected, it shows how long the connection lasts and "Disconnect
  Spotify everywhere". The connection is the Google account's: other browsers and devices have it when they next start or open this page, and
  lose it at their next request. Signing out of Cloud Booth leaves it.
- **`/spotify/liked`, `/spotify/playlist#{id}`:** the logo, the name, "OPEN SPOTIFY", and rows with "PLAY ON SPOTIFY" in place of a play
  button. A row with no link says why. Below 641px the album and the time are left out. Longer lists have "Load more".
- **Wording and logo follow Spotify's guidelines:** those two button texts as they are, the logo unaltered, never in a scheme's colours.

## Search

`/search`, over the collection already loaded. Nothing typed leaves the device: not in the URL, storage, logs, requests or the
remote-control snapshot. The matching is `crates/core/src/search.rs`.

- **Way in:** a link drawn as a box in the header. Below 641px it has a row of its own under the header's buttons, hidden on
  `/search` itself. On a keyboard "/" or Ctrl/Cmd+K. It is never a text field in the header: that would keep the TV remote's Left and Right.
- **Matching:** every word must match, in any order, as the start of a word, in the title, artist, album, label, genre, key, comment or
  file name. Case and accents don't matter. A word nothing matches is tried again as a typo, and the page then says "No exact match".
- **Narrowing:** `artist:`, `title:`, `album:`, `label:`, `genre:`, `comment:`, `key:8a`, `bpm:120-128`, `rating:>=4`, `added:2025`.
- **Results:** playlists found by name (4, then "Show all"), tracks (20, then "Show more tracks"), then the playlists that hold those
  tracks. A track plays in place, and the results it was played from stay the queue while the person types on. A playlist opens, and Back
  returns to the results. Enter moves to the first result.
- **The car** (its media app's own search page) finds the same tracks, in the same order, less those Drive has no file for (which
  can also change the order of playlists that match equally well by name). Headings:
  "Playlists" (up to 4 by name), "Tracks" (up to 100), "More playlists" (up to 20). A playlist opens, a track plays. The car's
  keyboard takes dictation, so a query that finds nothing is tried without words such as "play" and "by". The index is built with the
  first search, never at the start.
- **By voice** ("play …", in the car and through the phone's and TV's media service): what the assistant recognised (playlist, title,
  artist, album), else the phrase, else the phrase without words such as "play", "by" and "playlist". A playlist plays when the request
  says "playlist", when only a playlist has that name, or when it is called exactly that. "Play some music" plays the recent tracks, or
  the sets. Nothing found leaves alone what is playing.
- **Google TV:** the box takes the focus. For the arrows a found track counts as its whole row, so Down from the box reaches it.
  The box opens the TV's keyboard, which keeps the arrows until Back closes it. The player bar is hidden while it is open.

## Google TV (10-foot)

Built:

- **Safe area.** Text and focus rings stay inside a 5% overscan margin: 48px at the sides and 27px at the top and bottom
  (`--safe-x`, `--safe-y` on `.tv`). Only backgrounds reach the edge.
- **Type scale.** Base 24px (48 physical px); small and muted text 0.8em.
- **Focus.** A 3px `--cb-focus` ring, a shadow and a 2% scale, distinct from the now-playing accent bar. The play
  button's ring has a gap, so it reads against the accent fill.
- **D-pad order** is spatial (`nav.js`): arrows move to the nearest item in that direction, so the sidebar, the list and
  the player's buttons form one grid. Hidden items (the closed sidebar's) don't count, Left and Right don't jump to another
  row far above or below, and a button that was disabled while it worked keeps its place. Entering a list focuses its playing row, else its first row.
  The open drawer keeps the focus until Back, « or a pick closes it.
  Down from the last row enters the player bar at play/pause, and Up from the first row reaches the buttons above the list.
- **Focus stays put after play.** Focus that moves with no key press or tap within 600 ms goes back to the item the
  user was on. On the Bravia, focus landed on the player's Previous button after play. The suspected cause is the
  WebView taking focus back when playback starts; it did not reproduce on the emulator, so the guard is still to be
  confirmed on the Bravia.
- **Back** closes the open drawer, else goes to the previous page, and leaves the app from the first one.

**Proposed: lean-back Now Playing.** A full-screen view after a few seconds of no input while playing, and on the
remote's Down from the player bar:

- **Layout.** The title at 2.5em, the set or playlist under it, and a wide progress bar with times. The next three
  tracks sit in a row below.
- **Background.** Darkened, in the scheme's colours.
- **Controls.** D-pad Left and Right seek ±30s, centre toggles play, Back returns to the list. The media keys keep
  working.

Cost: a new view and a `uiIdle` timer; `services/player.rs` knows the queue.

## Tablet (Tab S11)

**Built in the web layout: three panes in landscape.** A touch tablet at least 1100px wide in landscape
(`pointer: coarse`, so desktop browsers keep the bottom bar) shows the sidebar at 210px, the list in the middle,
and the player as a **now-playing panel** on the right, 19rem wide, in place of the bottom bar: the title in full,
the waveform, a large seek bar and time, then 64px play and 48px previous and next. The panel is the same
`.player-bar` element, laid out by CSS only, so its classes and ids are unchanged. The Android
app gets it with the shared pages.

**Portrait (800px)** keeps two panes, the list at full width with the player bar at the bottom, and the sidebar as a
drawer. The web sidebar holds the whole playlist tree, so the tab row first proposed for the Android app's three
categories does not fit it.

The TV and the tablet show more at once than the phone; their layouts are not the phone's scaled up.

## Phone (S26)

**Proposed: a mini player that expands to Now Playing.**

- **Mini player.** One line (title, play/pause), always within thumb reach at the bottom.
- **Now Playing.** A tap or swipe up opens it full screen: a large seekable progress bar, ±15/30s, previous and next,
  and the queue. The same view serves the car mount and the booth, where a big play button and a big time readout
  matter most.

Cost: a new view and a seekable progress bar.

## Web app on these devices

- **Top bar.** "CLOUD BOOTH" is never cut short. Below 880px (a phone, a tablet in portrait) it stands alone, without
  "Music Collection".
- **Playlist table.** The title gets about 2.5 times the width of each other text column, and the table's minimum width
  follows the columns shown (`table_style` in `playlist.rs`), so hiding columns makes it fit a narrow screen; below that
  width it scrolls sideways inside its box. A dragged width wins. The expand column is there only when a row can expand.
- **Tempo and EQ.** With the DJ engine on, "EQ · Tempo" in the player bar opens a panel above it, at most 320px wide.
  The button is lit while anything is changed. Escape closes the panel.
- **Spec-pinned.** At 800×1280, `sidebar-layout.spec.ts` pins the drawer below 1000px, the Preview and Columns
  buttons under 34px and the notice under 48px. Larger hit targets there need a spec change, so they are not made.
- **Proposed.** Below 641px, the playlist table becomes two-line rows (title over artist, with length and play button).
  At 384px only the title fits beside the play button today. This changes the table's DOM, which a dozen specs read.

## Colour schemes

A scheme is one attribute: `<html data-theme="…">`. No attribute means `traktor`, the default. The saved choice is the
`localStorage` key `color-scheme:v1` on the web (there is no switcher in the UI yet), read before the first paint by
`index.html`. The Android app has no saved choice: dx's WebView does not keep `localStorage` across an app restart, so
it shows the default scheme; a per-device choice there needs storage on the Kotlin side (`MediaBridge`). Tokens are in [`crates/app/assets/css/schemes.css`](../../crates/app/assets/css/schemes.css), shared by both
surfaces:

| Token | Use |
|---|---|
| `--cb-bg`, `--cb-surface` | page, content panes |
| `--cb-deep`, `--cb-deep-2`, `--cb-deep-3` | player bar and inputs, sidebar gradient, raised chips |
| `--cb-line`, `--cb-line-strong` | borders and rules |
| `--cb-text`, `--cb-text-soft`, `--cb-text-2`, `--cb-muted` | text, from primary to muted |
| `--cb-accent` (+ `-rgb`, `-hover`, `-soft`), `--cb-on-accent` | brand, active, buttons; text on an accent fill |
| `--cb-playing` | the now-playing row, progress, the waveform's played part |
| `--cb-focus` | the Android app's D-pad focus ring |
| `--cb-wave` | the waveform's unplayed part |

| Scheme | Character | Accent / playing |
|---|---|---|
| `booth` | the original look: charcoal, GitHub-dark sidebar | orange `#ff6600` / orange |
| `traktor` (default) | Traktor-inspired: graphite greys, deck-A blue accent, deck-B orange for what plays. Colours only, no Native Instruments marks or assets | blue `#4ea6ea` / orange `#f39a2c` |
| `neon` | club: near-black violet | magenta `#ff3d9a` / cyan `#22d3ee` |
| `night` | true black for OLED and the car at night, low blue light | amber `#ffb000` / amber |
| `daylight` | light, for a bright booth or a terrace | burnt orange `#c2410c` / same |

`booth`'s token values are the literals the CSS had before schemes. Rating stars stay Traktor's orange `#ff6600` in every
scheme, as the status colours stay fixed.
The web CSS still has some greys of its own (`#1c2128`, `#2c3138` and a few more), so `daylight` is not complete on the web yet.

## Launcher icon

An adaptive icon, `android/media/src/main/res/mipmap-anydpi-v26/cb_launcher.xml` (also the round icon Google TV shows
under "Your apps"): a graphite record with a Traktor-blue label, a small cloud cut into the label and an orange tonearm, on `#151515`
(the `traktor` scheme's colours; no cloud silhouette, which reads as SoundCloud's mark), drawn on the 108dp grid inside the 66dp safe zone,
with a monochrome layer for themed icons. It has its own name because the generated app's `ic_launcher` would win over a library's.
The TV banner (`tv_banner.png`, 320x180) shows the same record and colours next to the name; it is rendered from
[`tv-banner.svg`](tv-banner.svg).
