# A Rust DJ engine plays the audio: gapless, crossfades, EQ, tempo and beat-matched transitions, on the web and on Android

Date: 2026-12-20

## Status

**Accepted** on 2026-12-20. Toni asked on 2026-12-20 for "the DJ features too. App too", with playback in Rust. Asked to choose on the same day, he picked:

- **Engine and ADR now; the wiring waits for the ports.** The crate is built and tested now. It is wired into the web player after the
  Dioxus cutover (§4) and into Android when `android/media` is ported, both per [ADR 20261220-17](20261220-17-rust-rewrite.md). Until then nothing changes for
  users, and the .NET app keeps playing through `player.js` as today.
- **The full feature set in the first slice:** gapless, crossfades, EQ, tempo with key lock, and beat-matched transitions.

The engine is implemented on `toini/feat/dj-engine`, stacked on `toini/rustify`. §5 (Android) is built on `toini/feat/android-dj-engine`; §4 (web) is built behind a switch, see the amendment of 2026-12-21.

## Context

- **Playback today.** `player.js` plays on two `HTMLAudioElement`s. The next track waits primed in the hidden one, which makes an advance
  near-gapless: about 12 ms locally (`tests/e2e/gapless.spec.ts`). The browser decides when and how a track starts, so there is no
  sample-exact start, no overlap, no EQ and no control over the beat phase.
- **ADR 17 §3 keeps `player.js` in JS,** because Rust compiled to WASM "would call the same browser APIs through a bridge, so it would gain
  nothing". That holds for the media element. It does not hold once Rust produces the samples itself: then the gain is the control. In
  cost, the `<audio>` element remains the cheapest way to play, so Rust playback buys features, not speed.
- **What the collection gives us.** Traktor writes a tempo (`TEMPO BPM`) and a beatgrid anchor (`CUE_V2 TYPE="4"`, on a downbeat) for every
  analysed track, plus load cues and loops. Gig preview already plays each track from its first load cue to the end of its last loop
  ([ADR 20261018-47](20261018-47-waveform-cue-markers-gig-preview.md) §4). Those points are where a DJ planned to mix.
- **Memory rules out whole-file decoding.** Web Audio's `decodeAudioData` decodes a whole file into memory, and a 2-hour recorded set is
  about 2.5 GB decoded. Decoding has to stream.
- **What can't be processed.** Cast plays the stream URL on the receiver, so nothing on the sender can process it. Discover's store streams
  come from CDNs that send no CORS headers (`player.js`, ADR 20261025-54 §2.3), so script can't read their bytes. Both have to stay on a
  plain media element.
- **Android needs Media3.** The lock screen, media buttons and the Polestar 2's car UI are all driven by a Media3 `MediaSession` /
  `MediaLibraryService` (ADR 17 §5). A session wraps any `Player`, not just ExoPlayer.
- **Targets.** wasm32 for the web; arm64 and 32-bit ARM (`armeabi-v7a`) for Android, because many Sony Bravia TVs have a 32-bit userland
  (ADR 17, spike findings).

## Options considered

### Web

| Option | Cost | What it gives up |
|---|---|---|
| A. Keep `<audio>` and add Web Audio nodes (`MediaElementAudioSourceNode` → `BiquadFilterNode`s, `playbackRate` with `preservesPitch`, two elements for a fade) | Least code | Not sample-exact: an element starts when the browser says, and `currentTime` jitters by tens of ms, so beats can't be placed. Time-stretch quality and range vary per browser |
| B. `decodeAudioData` and `AudioBufferSourceNode`s | Small | Whole-file decoding (2.5 GB for a set), and no key lock |
| **C. Rust engine in WASM: a worker decodes, an `AudioWorklet` mixes (chosen)** | A worker, a worklet and their message protocol | The browser's own decoders and its media-element conveniences (buffering UI, `<audio>`-driven WaveSurfer) on that path |

### Android

| Option | Cost | What it gives up |
|---|---|---|
| A. ExoPlayer plus a Rust `AudioProcessor` through JNI | Smallest change to Media3 | ExoPlayer feeds a processor one stream at a time: EQ and tempo work, but two tracks never overlap, so no crossfade and no beat-matched transition |
| B. Two ExoPlayers with volume ramps | No Rust on the audio path | Not sample-exact, so no beat sync; double the decoders and sessions |
| **C. A custom Media3 `Player` over the Rust engine, writing to `AudioTrack` (chosen)** | Our own `Player` implementation: state, audio focus, becoming-noisy | ExoPlayer's built-in handling of those, which we write ourselves |

### Scope of the first slice

Toni picked the full set (gapless, crossfade, EQ, tempo with key lock, beat-matching) over gapless only, or gapless with crossfade and EQ.

## Decision

1. **A new crate, `crates/dj-engine` (`tgd-dj-engine`): PCM in, PCM out.** It does no network or file I/O and keeps no clock. A host hands
   it bytes through a `Read + Seek` source, pushes the decoded frames in and pulls stereo `f32` frames out at the output rate. It builds for
   `wasm32-unknown-unknown`, `aarch64-linux-android` and `armv7-linux-androideabi` (checked on 2026-12-20), and has no `unsafe`. Modules:
   - `decode`: [symphonia](https://github.com/pdeljanov/Symphonia) 0.6 (MPL-2.0), for MP3, FLAC, AAC/M4A, ALAC, WAV and AIFF. Mono is
     played on both channels.
     - WAV, AIFF, FLAC, ALAC and MP3 decode to their exact length (the MP3 encoder delay and padding are trimmed), and seeks land on the
       exact frame. This is proven on ffmpeg-encoded fixtures (`crates/dj-engine/tests/formats.rs`).
     - **AAC in M4A is not exact.** symphonia 0.6 reads the MP4 edit list but does not apply it, so the encoder priming (1024 frames from
       ffmpeg, about 23 ms) and the padding stay in. That is 6 of the 1,545 tracks ADR 47 counted. A test pins it; the fix is a
       symphonia upgrade, or parsing the edit list ourselves.
     - A reader must report a dropped or cut-off request as an I/O error other than `UnexpectedEof`, which means the file ended. Then
       the host gets an error to reconnect on, not a track that ends early.
   - `deck`: one track's chain: input queue, then WSOLA tempo, then sample-rate conversion, then EQ. Its position is counted in track
     frames from the output, so it is exact.
   - `stretch`: tempo with key lock, by waveform-similarity overlap-add. The hop is 1024 frames and the search tolerance ±256 frames
     (5.8 ms at 44.1 kHz). Nominal positions never drift. At tempo 1 the output is the input.
   - `resample`: cubic Hermite. It converts the track's rate to the output rate, and does varispeed when key lock is off. At a step of 1
     it is bit-exact.
   - `eq`: a 3-band isolator (4th-order Linkwitz-Riley crossovers at 200 Hz and 2.5 kHz, with the bands kept in phase). A gain of 0 kills
     a band. Flat is bypassed, so the output is bit-exact with the input; gain changes glide over 256 frames.
   - `beatgrid`: tempo plus anchor, with snapping to beats and bars.
   - `transition`: plans each hand-over as **gapless**, a **crossfade**, or **beat-matched** (see 2).
   - `engine`: two decks, the planned transition and the equal-power crossfade, with events stamped with output frames (`Started`, `Ended`,
     `FadeStarted`, `Starved`).
2. **Transitions.** The defaults are in `TransitionOptions`; the host changes them per set or per user.
   - **Gapless:** the next track starts on the frame after the last one ends. This is today's behaviour, made exact.
   - **Beat-matched,** when both tracks have a grid and the incoming one needs at most ±8% tempo change (half and double time count):
     - The fade is 16 of the outgoing track's beats, ending on its last beat at or before its end point. It halves until both tracks
       have room for it.
     - The incoming track enters at its first beat at or after its start point that has the same position in the bar as the fade's
       first beat.
     - It plays at the outgoing tempo, then glides back to its own tempo over 32 beats.
   - **Crossfade:** when the tempos are too far apart (still on the beat), or when a track has no grid and a fade length in seconds is
     set.
   - In gig preview the start and end points are ADR 47's: the first load cue and the end of the last loop. A track with no loop cue
     (about half, per ADR 47), and every track outside gig preview, ends at its file's end. The host passes the decoder's duration as
     the end, because a track with no end can only hand over gaplessly.
   - A fade is never planned to start before the playing position. A track queued late gets the longest fade that still fits ahead,
     or a gapless hand-over.
3. **What the engine needs from the collection.** Per track: `TEMPO BPM`, the start of the grid cue (`CUE_V2 TYPE="4"`, in ms), and the gig
   preview range. These come from the NML parser that `crates/core` is porting (ADR 17 §1), and `Beatgrid::from_traktor` takes them as
   they appear in the NML.
4. **Web wiring, after the Dioxus cutover.** The `crates/app` port keeps `player.js` on `HTMLAudioElement` until the e2e suite is green
   and prod has cut over to it; the engine then replaces Drive playback in a PR of its own, so a failure is either the port or the
   engine, never both. This amends ADR 17 §3: `player.js` stays JS and stays the one player API, but it no longer always plays through
   `<audio>`.
   - **A dedicated worker** runs `Decoder` in WASM. It reads the stream proxy URL with synchronous range requests (synchronous XHR is
     allowed in workers), 256 KB at a time, or reads the prefetched blob when there is one. It posts the decoded frames as transferable
     `Float32Array`s. This reader has not been spiked yet; it is the first step of the wiring. If it proves too slow, the fallback is to
     fetch blocks ahead asynchronously and decode only from what has arrived.
   - **An `AudioWorkletProcessor`** runs `Engine` in WASM. It gets the compiled module over its `MessagePort`, renders 128-frame quanta,
     and posts the engine's events and its `wants` back.
   - **No `SharedArrayBuffer`,** so the app needs no cross-origin isolation headers, which would break the Google sign-in popup, Cast and
     the SoundCloud iframe.
   - **The engine path** is used for Drive tracks and sets. The **`<audio>` path** stays for Cast, Discover store streams, and any
     browser where the worklet or WASM fails to start, which then falls back with no error shown.
   - **The test hooks stay:** `element()`, `gaps()`, `primedState()` and the `player:track` / `player:element` events that
     `tests/e2e` uses. `gaps()` reports the engine's own measure (0 ms for gapless). WaveSurfer gets its position from the engine
     instead of from the element.
   - **Background play:** both paths set Media Session metadata and actions. Where the platform suspends an `AudioContext` in the
     background (mobile Safari), `player.js` hands the position over to `<audio>`, and DJ processing stops until the page is visible
     again.
5. **Android wiring, when `android/media` lands.**
   - **`EnginePlayer`,** a Kotlin `SimpleBasePlayer`, is the `Player` the `MediaLibraryService`'s session wraps. Lock screen, media
     buttons, the TV remote and the car keep working as Media3 clients and see no difference.
   - **It writes float PCM to an `AudioTrack`** from its own audio thread, calling `Engine::render` through `mobile-ffi` (UniFFI). A
     decode thread runs `Decoder` over a range reader on the cast-ticket stream URL (ADR 20261025-71).
   - **It handles audio focus and becoming-noisy itself,** which ExoPlayer used to do.
   - **The phone, tablet, TV and car share it.** The car gets gapless playback and transitions, but no EQ or tempo controls, because
     AAOS draws its own UI.
6. **While casting, no DJ processing.** The receiver plays the stream URL, and transitions on Cast stay as they are today.
7. **Tests.** The engine is covered by 44 table tests next to the code and 3 decoder tests over encoded fixtures. Among them:
   - gapless is checked sample-exact across a hand-over;
   - through a beat-matched fade, incoming beats are checked against outgoing beats:
     - within 1 ms with key lock off;
     - within the stretch tolerance (about 6 ms) with key lock on, the default, from 44.1 kHz tracks into 48 kHz output;
   - the crossfade is checked for constant power, and the EQ for flat bypass and band kills;
   - WSOLA is checked for transparency at tempo 1, for pitch kept at +6%, and for no drift over 20 s.

   When the engine is wired in, the existing e2e contract keeps passing, and new specs cover a crossfade and a beat-matched gig preview.

## Consequences

- One engine for web, phone, tablet, TV and car. The transitions a DJ plans in Traktor (cue points and grid) drive the playback directly.
- **Quality.** WSOLA with a ±256-frame search sounds clean within a turntable's ±8% for most material, but is weaker than commercial
  stretchers on dense, tonal material. Rubber Band is GPL and is not an option for this repo. The stretcher sits behind one module, so a
  better one can replace it.
- **CPU.** WSOLA does about 260 normalised correlations of 256 points per 1024-frame hop. That is fine on phones, but still has to be
  measured on the 32-bit Bravia.
- **Battery.** The stock players cost less: `<audio>` decodes natively, and ExoPlayer can hand a plain stream to the audio DSP
  (offload) with the screen off. The engine decodes and mixes on the CPU, so it buys sample-exact control, not speed.
- **The web path gives up** the browser's own decoders and buffering events for Drive tracks. `player.js` owns the reconnect and backoff
  logic for the worker's range reads.
- **Risks that stay open until the wiring:**
  - the worker's synchronous range reads (§4), which have not been spiked;
  - mobile Safari's background suspension;
  - the worklet's WASM module transfer on Safari;
  - Android audio focus done by hand.
- Nothing changes in prod until the Dioxus cutover is done or `android/media` is ported, and the engine is wired.

## Amendment 2026-12-21: the web wiring, behind a switch first

§4 is built as decided, with these choices and departures:

- **A crate of its own, `crates/dj-web`,** wraps the engine for wasm-bindgen: `WebDecoder` for the worker and `WebEngine` for the
  worklet. It builds **one WASM module** for both. The page compiles it once and hands the compiled `WebAssembly.Module` to the worker
  (`postMessage`) and to the worklet (`processorOptions`). `build-web.sh` always builds it in release, because unoptimised WSOLA on the
  audio thread glitches.
- **The worker and the worklet talk over a `MessageChannel`,** so decoded frames never pass through the page. The worklet asks for
  frames every 16 quanta, with the frames it has received. The worker decodes what is asked for, minus what is already on its way. A
  generation number on every feed drops frames decoded before a seek.
- **The sync-XHR reader works:**
  - It reads 512 KB aligned blocks and keeps the last 4, because probing and seeking jump between the start, the end and the middle
    of a file.
  - Locally a track opens in 1-11 ms with one request.
  - A failed or short answer is an error other than `UnexpectedEof`. The worker reconnects on its own with backoff, from where
    decoding stopped. A 401 goes to `player.js`, which renews the session as it does for `<audio>`.
  - The async fetch-ahead fallback was not needed.
- **The AudioWorkletGlobalScope has no `TextDecoder`,** which the wasm-bindgen glue creates when it loads. `js/dj/text-polyfill.js`
  supplies one.
- **On with `localStorage` `player:engine` = `on` first, off by default.** Making it the default for Drive tracks is a later
  change, once it has played in prod. With the switch off, `player.js` behaves exactly as before, and the existing e2e contract
  covers that.
- **The app owns the advance, as before.**
  - When the engine hands over, `player.js` reports `ended`, or `previewEnd` in gig preview, for the outgoing track.
  - The app's next `play()` takes the deck that already plays instead of loading the file again.
  - `plan()` now carries each track's tempo, grid cue, preview end, and whether the player moves on to it by itself.
  - The next track is queued in the engine only when it does: continuous play or gig preview. The Next button's target is not
    queued.
- **Transitions mix only in gig preview.** That means a beat-matched fade, or a crossfade on the beat, per §2. Continuous play stays
  gapless, as today, and is now sample-exact.
- **`Engine::set_end`** is new. It moves the playing track's end point when gig preview is turned on or off for it, and plans the
  queued track again.
- **No element on the engine path:**
  - `element()` returns `null`. The waveform draws without one, as it does while casting. Its cursor follows `player:time`
    events, and a click seeks through the player.
  - `gaps()` reports the engine's own gap: 0 ms for gapless, 0 for fades. `engineState()` is a new test hook.
- **Falls back to `<audio>`, with no error shown:**
  - a store stream (no CORS);
  - Cast, which plays on the receiver (§6);
  - a file the engine cannot open, other than with a 401;
  - a browser where the worklet or WASM fails to start.
- **Not built yet, still open:**
  - Media Session on the engine path;
  - the mobile Safari hand-over to `<audio>` when the page is hidden;
  - moving a streaming track onto its prefetched Blob mid-play (the engine uses the Blob only when the download finished before
    the track opened);
  - EQ and tempo controls in the UI.

  These come before the engine path becomes the default.


## Amendment 2026-12-22: the incoming track is the current one from a fade's first frame

A beat-matched preview of real tracks in prod cut its crossfade off after about a second. The engine still called the outgoing track
current during a fade, so the app, which had moved on, did not recognise the deck that already played and loaded the file again.

- **`Engine::current()` is the incoming track from the first frame of a fade,** as `Started` already said. `position`, `seek` and
  `set_end` follow it: a seek during a fade ends the outgoing track at once and moves the incoming one. This holds on Android too.
- **Turning Continuous off, or leaving gig preview, plans the queue again,** so the engine does not hand over by itself to a track the
  app no longer moves on to.

## Amendment 2026-12-22: a playing track moves to its downloaded copy

A track that starts streaming no longer streams to its end. When its prefetch completes, the page hands the Blob to the decode worker,
whose reader answers every later read from it (`StreamThenBlob` in `crates/dj-web`). The decoder stays as it is and nothing is
re-probed, so there is nothing to hear. A track that is reconnecting reads on from the copy at once.

A track opened while there is no network, or while the server fails, goes to `<audio>` for that load only. A file the engine cannot decode
stays there.

## Amendment 2026-12-22: a hidden page hands over to `<audio>`

- **A silent carrier.** While the engine plays, the page's `<audio>` element loops ten seconds of silence. It holds the media keys and the
  lock screen, keeps the element allowed to play later without a click, and tells when the browser refuses to play without one.
- **Parked.** When the page is hidden and the browser suspends the `AudioContext`, `<audio>` takes the track over at the engine's
  position. Tracks then follow each other as on the `<audio>` path, without mixing. When the page shows again the engine takes over.
  A browser that keeps the context running, as desktop Chrome does, never parks.
- **`element()` is `null` whenever the engine is on,** parked or not: the element may hold the carrier. The waveform follows
  `player:time`, and the remembered position (`playback:v1`) follows the new `player:position` event. Until now the position was not
  saved on the engine path.
- **What is asked while a track opens is kept.** Play, pause, a seek or a new preview range that comes before the engine has the file is
  applied when it opens, also when the open waits for a sign-in or falls back to `<audio>`. An expired session is renewed silently once
  per failure: a renewed token that is refused too asks for a sign-in, and a later expiry in the same track is renewed again.
- **Play after the end starts the track again,** as `<audio>` does. The engine lets go of a track that has ended, so `player.js` opens it
  again, from the top or from where a seek has put it since.
- **Checked in desktop WebKit** (Playwright's, all the engine specs), which also settles the open question of passing the compiled WASM
  module to a worklet there. **Not checked on an iPhone:** when iOS suspends the context, and whether it lets the element start from a
  hidden page, need a real device before the engine becomes the default.

## Amendment 2026-12-22: Media Session

Media keys, headset buttons and the lock screen show and control what this tab plays, on the engine path and the `<audio>` path alike.
It is a web-only Rust module (`crates/app/src/services/media_session.rs`) that calls the player service, so gig preview and the queue
behave as from the player bar. `web-sys` has the API only behind `web_sys_unstable_apis`, so the module declares the few bindings it
uses. While casting or controlling another device the tab gives the media keys up. There are no skip-by-seconds buttons: iOS shows
those in place of Previous and Next. On Android the Media3 service has its own session (§5).

## Amendment 2026-12-22: seeking in an MP3

An MP3 has no index, so symphonia's exact seek reads every frame on the way: 72 MB to the middle of an hour at 320 kbit/s.
`Decoder::seek` stays exact, for cue points and beat-matched fades, and finds the place in one of two ways:

- **Constant bit rate:** a frame's byte is worked out from the bit rate and checked by looking for the frame there
  (`crates/dj-engine/src/mp3.rs`). A seek reads some 100 KB, wherever it goes.
- **Variable bit rate,** or frames that are not where they should be: read up to there, as before. Nothing in such a file says exactly
  where a time is. In Toni's collection no MP3 over 20 minutes
  shows a variable rate.

Both now give, sample for sample, what playing up to there gives. Before, an MP3 seek was wrong for the first frame, and 25 ms late at
the very start of a file.

## Amendment 2026-12-22: tempo, key lock and EQ in the web player

"EQ · Tempo" in the player bar opens three bands (-24 dB, which silences the band, to +6 dB), the tempo (±8%) and key lock.

- **The settings are the player's, not a track's:** `Engine::set_player_tempo` and `set_player_eq` hold for the track that plays and
  those after it. They are not remembered: a reload starts flat.
- **Beat-matching works on top of the player's tempo.** The incoming track glides back to it, not to its own. A tempo change during a
  fade waits until the fade ends, so the beats stay together.
- **Only where the engine plays.** With the engine off, on Cast, or when another device plays, the button is not there. `<audio>` standing
  in for the engine on a hidden page keeps the tempo and key lock, but has no EQ.
- **Android has no controls yet.** The engine there has the same calls; the app does not reach them.

## Amendment 2026-12-23: sample-rate conversion by a windowed sinc

`resample` was a 4-point cubic Hermite curve. Measured with pure tones from a 44.1 kHz file on a 48 kHz output, it lost 1.7 dB at 15 kHz
and added false tones only 14 dB below the music there (26 dB at 10 kHz). It is now a sinc under a Kaiser window, 24 zero crossings on each
side: level within 0.1 dB up to 18 kHz, and false tones more than 90 dB down. Chromium's own conversion of the same file is at 74 dB, with
0.7 dB lost at 18 kHz.

- **Same rate in and out is still bit-exact.** When the output rate is lower, or varispeed plays faster, the kernel widens with the step,
  so what does not fit is filtered out instead of folding back.
- **A track's edges are mirrored, not padded with silence.** Interpolating towards silence made one low frame where two tracks meet, a
  tick in a continuous mix split into tracks.
- **Cost:** about half as much CPU again: 0.3% of one core on an M-series Mac for a whole mix, 0.6% in a beat-matched fade with key lock on
  both decks (`examples/bench.rs`). The weights are stored in the order they are read, for the small caches of TV chips.
- **No cheaper filter for slow devices,** because of that headroom: a TV core 20 times slower than the Mac's would spend an estimated 12% on
  the worst fade. Not measured on the 32-bit Bravia. If the bench there says otherwise, `LOBES` is the number to lower: the cost follows it.
- `cargo run --release -p tgd-dj-engine --example render` writes the engine's output to a file, to compare with another player's.

## Amendment 2026-12-23: one mixing rule on every device

The web mixed only in gig preview. The phone, tablet and TV never mixed, because the app handed the player no tempo or beatgrid, and the
car mixed any two tracks with a tempo, in ordinary playlists too. The same playlist now sounds the same everywhere:

| Device | Ordinary playlist, with Continuous | Gig preview ("Preview set") |
|---|---|---|
| Web, phone, tablet, TV | gapless | mixed, on the beat when both tracks have a tempo |
| Car | gapless | has none |

- **The app sends the player each queued file's tempo, grid cue, start, end and whether to mix into it** (`QueueItem`, `MixRule.kt`). The
  engine stops at a preview's end and starts the next track at its load cue by itself, so this also works with the screen off. Before,
  the page watched for the end and sought to the load cue after the track had started.
- **Whether two tracks mix is the incoming one's setting alone** (`DjItem.mix`), as on the web. A track without a tempo follows
  gaplessly, in gig preview too. So does a recorded set, unless Traktor has analysed it and written a tempo.
- **`DjPlayer::set_end`** moves the playing track's end, when gig preview is turned on or off or a seek goes past the end.
- **The car's own mixing stays in the code behind `MixRule.MIX_IN_CAR`, which is off.** With it on, every playlist in the car mixes,
  except into and out of recorded sets. It is there in case a "mix in the car" setting is wanted.

## Amendment 2026-12-23: the engine is the web's default, except in Safari and on iPhone and iPad

Drive tracks on the web play through the engine without a switch. The gaps §4's 2026-12-21 amendment listed are closed.

- **Chromium's browsers and Firefox get it.** Playwright's Firefox passes every engine spec.
- **WebKit stays on `<audio>`:** Safari, and every browser on an iPhone or iPad. In Playwright's WebKit on Linux the engine specs pass, but the
  page stopped answering after a reload in 2 of about 70 runs of one spec with the engine, and in none of 38 without it. The cause is not
  known, nor whether Safari itself does it. On an iPhone or iPad it has also not been checked when iOS suspends a hidden page's audio.
- **`localStorage` `player:engine` still decides when it is set:** `off` keeps a browser on `<audio>`, and `on` tries the engine in Safari or on an iPhone.
- **The way back** is that switch for one browser, and `engineByDefault()` in `player.js` for everyone.
- **The e2e contract runs on the engine.** The playback specs run a second time on `<audio>` (project `audio-element`), because Safari and iPhones use it
  and the engine falls back to it. Specs about what only an element has (the primed spare one, its speed, its errors) run on `<audio>` alone.
