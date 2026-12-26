# Spotify playlists and liked tracks are listed in Cloud Booth and play in Spotify

Date: 2026-12-22

## Status

**Accepted** (2026-12-23). Toni asked for "my Spotify playlists and tracks" in Cloud Booth (2026-12-22), has Spotify Premium, and
accepted Spotify's developer terms with the risks below. Tests run against a fake Spotify. A server without the three `Spotify__*`
values shows nothing of Spotify. **Amended 2026-12-26**: one connection per person, kept by the server (at the end).

## Context

Spotify has a Web API for playlists and saved tracks. What may be done with them is set by its
[developer terms](https://developer.spotify.com/terms) (last updated 2026-12-08), its [developer policy](https://developer.spotify.com/policy)
(the version effective 2027-01-07, which a new developer must follow from sign-up) and its
[design guidelines](https://developer.spotify.com/documentation/design). Read on 2026-12-22:

- **No mixing.** Policy III.7: no device or system may "segue, mix, re-mix, or overlap any Spotify Content with any other audio content
  (including other Spotify Content)". Terms IV.2.2.c: no stream ripping. The Web Playback SDK gives no raw audio. So a Spotify track can
  never go through the DJ engine.
- **No analysis.** Policy III.13: Spotify content is not analysed for any purpose. So no waveform, no beat grid, no key.
- **No lasting copy.** Terms IV.3: metadata is cached only as long as the app needs it. No database, no compilation.
- **Not blended with other services.** Policy III.5: no product "integrated with streams or any other content from another service". The
  design guidelines: Spotify content is never seated next to content from similar services, and gets a shelf of its own.
- **Attribution.** Policy II.4: the logo and a link back wherever its content shows. Approved link texts include "OPEN SPOTIFY" and
  "PLAY ON SPOTIFY".
- **Devices.** Terms II: approved devices are "desktop computers, laptops, netbook PCs, tablets, mobile, and other similar devices". A TV
  and a car are not named.
- **People.** The Personal tier needs an owner with Premium and serves up to five accounts, added by hand. Non-commercial only.
- **Agreements.** Terms V.11 and V.12: the person agrees to an end-user agreement and sees a privacy policy first. V.8: a disconnect that
  works, and personal data deleted within five days.
- **AI tools.** Terms IV.4.1: AI-assisted development tools may be given documentation and samples, never other Spotify content.
- **Sign-in.** A refresh token lasts 180 days from the sign-in and is not extended by use. An access token lasts an hour. There is no
  endpoint to revoke a grant: a person removes the app at [spotify.com/account/apps](https://www.spotify.com/account/apps/).

## Options considered

How a Spotify track plays:

| Option | Cost | What it gives up |
|---|---|---|
| **Link out**: "PLAY ON SPOTIFY" opens the track in Spotify (chosen) | None: no Premium check, no extra scopes, works on web, phone and tablet | Playing inside Cloud Booth |
| Web Playback SDK on the web | Spotify's JS in the page, three more scopes (including email), Premium, a second player beside ours that must never overlap it. WebView support is not documented | Simplicity. Still no mixing, waveform or Cast |
| App Remote SDK on Android | A beta SDK in Kotlin, the Spotify app installed, Premium | As above, on phones and tablets only |
| Remote-control Spotify through the Web API (Connect) | Playback scopes, Premium, polling for state | As above; the sound comes from another app or device |

Playing Toni's own file when it matches a Spotify track:

| Option | Cost | What it gives up |
|---|---|---|
| **Don't match** (chosen for now) | None | Spotify playlists cannot be mixed, even where Toni owns the track |
| Match while a playlist is open, in memory: ISRC (the recording's standard code) if the NML has it, else artist, title and length | Moderate: `core` has the matching parts. A "play my file" action on matched rows, playing from Drive with every DJ feature | Certainty about the terms: no clause names matching or substituting a local file, but III.5 (integration with other content) and III.13 (no analysis) can be read against it. `external_ids.isrc` is marked deprecated |
| Copy a Spotify playlist into a Traktor playlist | Large | Not allowed as a stored copy (IV.3) beyond what III.9 permits for the person's own data; the app is read-only on Drive |

Where the refresh token lives: a server database (none exists, and personal data would then be stored), the Google session's
payload (one cookie would carry two grants with different lives), or **a sealed session of its own** (chosen).

## Decision

1. **Read-only lists, and playback in Spotify.** Cloud Booth lists playlists and liked tracks, shows a list's tracks, and links each one to
   Spotify. Scopes are `playlist-read-private` and `user-library-read`, nothing more. A row that cannot be opened (removed, a local file,
   blocked in the country) says why.
2. **Off until configured, and until connected.** Without `Spotify:ClientId`, `ClientSecret` and `RedirectUri` the server answers
   `available: false` and no page shows anything of Spotify. With them, the sidebar has one link, "Connect Spotify", and no request goes
   to Spotify before someone connects. The connect page states the limits and links the terms before "Accept and connect".
3. **Sign-in is one flow for the browser and the Android app.** Authorization Code with the client secret on the server. The app starts a
   sign-in (ten minutes, in memory, at most 32), opens Spotify in a browser and polls. The callback finishes at once in the browser that
   started it (a `tgd_spotify_link` cookie). In any other browser, as with the Android app, it asks the person to compare a six-digit
   number first, so a link sent by someone else cannot attach the wrong account unnoticed.
4. **The session is sealed like Google's** (ADR 20261101-38, ADR 20261220-52), under its own name so neither opens as the other, and bound
   to the Google account that made it. A browser holds it as the `tgd_spotify` cookie (HttpOnly, SameSite=Strict, path `/api/spotify`), the
   Android app as an opaque value. It ends 180 days after the sign-in. The server keeps access tokens in memory only.
5. **Kept apart from everything else.** Spotify has its own sidebar section and pages, under its logo. Its rows are types of their own that
   the player, prefetch, waveforms, Cast, remote control and the media service never see. They are held in the page's memory only: nothing
   is written to `localStorage`, IndexedDB, the file cache or the logs. Cloud Run logs every request's URL and `Referer`, so a playlist's id
   is never in one: the API takes it in a request body, and the page's address has it in the fragment, which browsers do not send.
6. **Not on the TV or in the car.** The terms do not name them, and the car's media app has no pages to show a list on. The app hides the
   section on a TV.
7. **Disconnecting** deletes the session on that browser or device, and so does signing out of Cloud Booth. The page links to Spotify's own
   list of apps for removing the grant.
8. **Tests use made-up data only** (`tests/e2e/fake-spotify.mjs`). No real answer from Spotify is recorded, logged or shown to an AI tool. A
   check against the real account is done by its owner, looking at their own screen.

## Consequences

- **What Toni does not get**, on any device: Spotify tracks in crossfades, beat-matched transitions, EQ, tempo, key lock, waveforms, cue
  markers, gapless sets, Cast from Cloud Booth, remote control or offline play. Not in this version: playing inside Cloud Booth, Spotify
  on the TV or in the car, and matching to own files. Spotify's own apps for Google TV and the car do play these playlists.
- Every six months the connection must be made again. Each browser and device connects by itself.
- Spotify's own editorial playlists may be listed but not opened: the API answers 404, and the page says so.
- **Open risk: III.5 and the design guidelines.** Cloud Booth also shows Bandcamp, Discogs and SoundCloud in Discover. Spotify content
  has its own section and pages and is never mixed with theirs, but a strict reading could still object to one app holding both. The
  consequence would be Spotify disabling the client id; the rest of the app does not depend on it.
- The terms change often (twice in 2026). Read them again before widening this: playback, matching, more people, or a public listing.

## Amendment 2026-12-26: one connection per person, kept by the server

Toni connected on the laptop and was asked again on the tablet: "Do i need to login to Spotify on all devices?? … Not good!" This
replaces decision 4 (each browser and device holds its own sealed session) and decision 7 (disconnecting, or signing out, ends it on
that device), and the consequence "Each browser and device connects by itself". The rest of the ADR stands.

### Options considered

A device that never saw the sign-in can only learn of it from something shared. Checked on 2026-12-26:

| Option | Cost | What it gives up |
|---|---|---|
| **Firestore**, one document per person (chosen) | One API enabled and one database in europe-north1. Free: 50,000 reads and 20,000 writes a day for one database per project. TTL deletes cost $0.01 per 100,000 | "The server has no database" |
| Cloud Storage, one object per person | The API is on already. Conditional writes and deletion by age exist | The free tier: it covers three US regions only |
| Secret Manager, one secret per person | The API is on already | Six free versions in all, no conditional write on a value, and the server would need the right to create secrets |
| Google Drive's app folder | None in GCP | A new Google permission for everyone, and Drive stays read-only today |
| Passing the session on when a device is paired | None | Devices paired before Spotify was connected, and other browsers, which are not paired |

### Decision

1. **One document per Google account**, `spotify_connections/{user key}`. The user key is the HMAC the server computes from the Google
   identity it verified (`auth/identity.rs`): nothing a client sends names a document, and the name holds no email or Google id. The server
   reads it on every Spotify request, so a change made on one device holds for the others at their next request.
2. **Sealed at rest** with the server's key under a name of its own (`p2`, `spotify_connection`): neither the old sessions nor the Google
   ones open as it. The document has the sealed refresh token and an expiry time, nothing else. Access tokens and lists stay in memory.
3. **Only the server reaches it**, as the service's own account through Firestore's REST API. Firestore refuses anyone
   without that account's or the owner's rights.
4. **Disconnecting ends it everywhere** and removes the token at once. What stays is the time it ended, for at most 180 days: without
   it, a device that still holds a session from before this amendment would bring the connection back. Signing out of Cloud Booth on a
   device only forgets the lists there.
5. **It ends with the grant**, 180 days after the sign-in. The server ignores it from that moment, and Firestore's TTL deletes the
   document, typically within a day.
6. **What devices held is carried over.** A browser's `tgd_spotify` cookie or the app's `X-Spotify-Session` becomes the person's
   connection on its next request, if it is that Google account's and there is no connection and none ended since. The server then deletes
   the cookie, and the app its value. None are made any more.
7. **Two devices at once.** Every write but a new sign-in and a disconnect names the version it replaces. A write that lost reads again. So a refresh
   that ends after a disconnect does not undo it, and when Spotify replaces the refresh token, one of two servers (a deploy runs two
   revisions) stores it and the other uses that one. A refused refresh token counts as the end only if the document is still the one it
   came from.
8. **When the store does not answer**, the Spotify routes answer `503 store_unavailable` and the page says so. It never reads as "not
   connected". A sign-in that cannot be stored fails. A replaced refresh token is kept in memory and stored at the next request. The rest of
   the app does not depend on the store.

### Consequences

- The server now stores personal data: a sealed credential. `/privacy` says so. Whoever has both the database and the cookie secret could read
  the person's playlists and liked tracks, and nothing more, until the grant ends.
- Rotating `RemoteAuth:TicketSecret` changes the user keys, so everyone connects again; the old documents still expire. Rotating
  `AuthSession:CookieSecret` with the old one in `PreviousCookieSecrets` reseals a connection when it is next used. Spotify stays off without
  either secret.
- The Android app installed before this works with it unchanged, except that signing out of it disconnects Spotify everywhere,
  because it calls the same route for both.
- Firestore's location cannot be changed later. Point-in-time recovery stays off, and there are no backups: a lost database costs a sign-in.
