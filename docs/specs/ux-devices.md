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

- **The Android app** (`crates/app/src/android/`): the native experience on all three, a small Dioxus UI over the Media3
  service (browse tree, player bar). It picks its layout from Android's UI mode and the width: phone column below 720px,
  sidebar plus list from 720px, `.tv` (10-foot) in TV UI mode.
- **The web app** (`crates/app/src/`, everything else): the full app (playlist table, waveform, Discover, crates, cast,
  remote) in a browser. On these devices it is the browser fallback; its layouts are the desktop layout, the docked
  sidebar from 1000px and the drawer below.

## Shared rules

- **Touch targets** are at least 48 CSS px (`--hit` in `android.css`) on touch screens.
- **Focus and playing never share one look.** Focus is a ring in `--cb-focus` (light on dark schemes) with a small
  lift; what is playing is the accent bar on the row's left edge and the title in `--cb-playing`.
- **Colours come from scheme tokens** (below); status colours (preview yellow, error red, success green) are not themed.

## Google TV (10-foot)

Built:

- **Safe area.** Text and focus rings stay inside a 5% overscan margin: 48px at the sides and 27px at the top and bottom
  (`--safe-x`, `--safe-y` on `.tv`). Only backgrounds reach the edge.
- **Type scale.** Base 24px (48 physical px); titles 1.5em; secondary text (subtitles, crumbs) 0.8em and the player
  time 0.9em, never below 19 CSS px.
- **Focus.** A 3px `--cb-focus` ring, a shadow and a 2% scale, distinct from the now-playing accent bar. The play
  button's ring has a gap, so it reads against the accent fill.
- **D-pad order** is spatial (`nav.js`): arrows move to the nearest item in that direction, so the sidebar, the list and
  the player's buttons form one grid. Entering a list focuses its playing row, else its first row.
- **Focus stays put after play.** Focus that moves with no key press or tap within 600 ms goes back to the item the
  user was on. On the Bravia, focus landed on the player's Previous button after play. The suspected cause is the
  WebView taking focus back when playback starts; it did not reproduce on the emulator, so the guard is still to be
  confirmed on the Bravia.
- **Back** goes up one level of the browse tree, then leaves the app (unchanged).
- **Progress** is a 6px bar inside the safe area.

**Proposed: lean-back Now Playing.** A full-screen view after a few seconds of no input while playing, and on the
remote's Down from the player bar:

- **Layout.** The title at 2.5em, the set or playlist under it, and a wide progress bar with times. The next three
  tracks sit in a row below.
- **Background.** Darkened, in the scheme's colours.
- **Controls.** D-pad Left and Right seek ±30s, centre toggles play, Back returns to the list. The media keys keep
  working.

Cost: a new view and a `uiIdle` timer in `src/android/mod.rs`, and `PlayerState` needs the queue's next items from
`MediaBridge`.

## Tablet (Tab S11)

Built: 48px hit targets; the sidebar plus list layout from 720px, both ways up.

**Proposed: three panes in landscape, two in portrait.**

- **Landscape (1280px).** The categories rail (Sets, Playlists, Recent) narrows to icons and labels at 12rem. The list
  in the middle shows the level's children. A **now-playing panel** on the right, 22rem wide, takes the bottom player
  bar's place: title, set, a large progress bar, transport and the up-next list.
- **Portrait (800px).** The sidebar becomes a top tab row (Sets · Playlists · Recent), so the list gets the full width.
  The player bar stays at the bottom.

Cost: CSS plus a now-playing panel component, which can be the TV's Now Playing view in a narrower frame.

## Phone (S26)

Built: 48px hit targets for the transport and Back; the play button 64px wide.

**Proposed: a mini player that expands to Now Playing.**

- **Mini player.** One line (title, play/pause), always within thumb reach at the bottom.
- **Now Playing.** A tap or swipe up opens it full screen: a large seekable progress bar, ±15/30s, previous and next,
  and the queue. The same view serves the car mount and the booth, where a big play button and a big time readout
  matter most.
- **Sign out** moves from the bottom of the library list, where a stray tap reaches it, into a small menu on the top bar.

Cost: a new view and a seekable progress bar (`bridge::seek` exists) in `src/android/mod.rs`.

## Web app on these devices

- **Phone (below 641px).** The top bar shows the wordmark alone, so "TRAKTOR" is not cut to "TRAK…".
- **Spec-pinned.** At 800×1280, `sidebar-layout.spec.ts` pins the drawer below 1000px, the Preview and Columns
  buttons under 34px and the notice under 48px. Larger hit targets there need a spec change, so they are not made.
- **Proposed.** Below 641px, the playlist table becomes two-line rows (title over artist, with length and play button).
  At 384px only "C4 202…" of a title fits today. This changes the table's DOM, which a dozen specs read.

## Colour schemes

A scheme is one attribute: `<html data-theme="…">`. No attribute means `booth`. The saved choice is the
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
| `booth` (default) | today's look: charcoal, GitHub-dark sidebar | orange `#ff6600` / orange |
| `traktor` | Traktor-inspired: graphite greys, deck-A blue accent, deck-B orange for what plays. Colours only, no Native Instruments marks or assets | blue `#4ea6ea` / orange `#f39a2c` |
| `neon` | club: near-black violet | magenta `#ff3d9a` / cyan `#22d3ee` |
| `night` | true black for OLED and the car at night, low blue light | amber `#ffb000` / amber |
| `daylight` | light, for a bright booth or a terrace | burnt orange `#c2410c` / same |

`booth`'s token values are the literals the CSS had, so the default renders as before and the e2e colour assertions hold.
The web CSS still has some greys of its own (`#1c2128`, `#2c3138` and a few more), so `daylight` is not complete on the web yet.

## Launcher icon

An adaptive icon, `android/media/src/main/res/mipmap-anydpi-v26/cb_launcher.xml` (also the round icon Google TV shows
under "Your apps"): an orange cloud holding a record on `#141414`, drawn on the 108dp grid inside the 66dp safe zone,
with a monochrome layer for themed icons. It has its own name because the generated app's `ic_launcher` would win over a library's.
The TV banner (`tv_banner.png`) is unchanged.
