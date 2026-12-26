# HTTP API

Every route the server serves, with its guard. The Rust server (`crates/server`) must match this before cutover. Rows marked
*(device sessions)* are new in [ADR 20261220-52](../decisions/20261220-52-device-sessions.md).

**Origin checks:**
- **strict**: `Origin` must be present and name our host.
- **loose**: `Origin`, else `Referer`, must name our host or `www.gstatic.com`. A request with neither header passes.
- **same-site**: like loose, but `www.gstatic.com` is not allowed (`IsSameSiteOrDirect` in `DiscoverEndpoints.cs`).

**Development-only seams** (the server refuses to start with them anywhere else): `RemoteAuth:FakeUsers`,
`GoogleOAuth:TokenEndpoint`/`RevokeEndpoint`, and `Drive:FilesEndpoint`, which points the media relays at a fake Drive
(`tests/e2e/fake-drive.mjs`, used by the Android emulator run), and `Spotify:AuthorizeEndpoint`/`TokenEndpoint`/`ApiBase`
(`tests/e2e/fake-spotify.mjs`) and `Spotify:StoreEndpoint` (`tests/e2e/fake-firestore.mjs`).

**Middleware:** forwarded headers (Cloud Run), static files, a 30/min per-IP rate limit (`AuthSession:RateLimitPerMinute`, rightmost `X-Forwarded-For`) on every `/api/auth/*` route except `config`, and fallback to `index.html` with `Cache-Control: no-cache`. *(Rust server)* A file dx named after its content hash (`*-dxh<hex>.*`, the wasm, JS and CSS bundles) is served with `Cache-Control: public, max-age=31536000, immutable`; `index.html` keeps `no-cache`, and the unhashed JS glue (`player.js`, `auth.js`, …) gets no `Cache-Control`, so it is revalidated.

| Method and path | Guard | Does |
|---|---|---|
| `GET\|HEAD /api/proxy/drive/{fileId}` | loose; token from `tgd_session` (server token cache), else the `drive_token` cookie | Relays `drive/v3/files/{id}?alt=media` with Bearer. Forwards `Range`/`Content-Range`, caps ranges at 8 MiB slices, and streams chunked when there is no range |
| `GET\|HEAD /api/proxy/cast/{fileId}?ticket=` | loose; ticket only, cookies ignored | Same relay. Answers `401` with `X-Cast-Ticket: no-token` when the grant holds no live token |
| `GET /api/auth/config` | none | `{codeFlow: bool}`: true when the client secret and cookie secret are configured |
| `POST /api/auth/code` | strict, `X-Requested-With: XMLHttpRequest`, rate limit | Exchanges a GIS code (`redirect_uri=postmessage`), applies the allowlist, sets `tgd_session` |
| `POST /api/auth/token` | strict, `X-Requested-With`, rate limit; *(device sessions)* or `Authorization: Device <d1.…>` | Refreshes through single-flight `SessionTokens`, re-issues the cookie (180 d sliding) and returns the access token and expiry. *(device sessions)* With `Device`, no cookie: the body also carries a resealed `device_session` |
| `POST /api/auth/logout` | strict, `X-Requested-With`, rate limit | Revokes the grant at Google and clears the cookie |
| `POST /api/auth/device/code` *(device sessions)* | rate limit; the code is the proof | Body `{code, code_verifier, redirect_uri, client_id}`, `client_id` one of `RemoteAuth:GoogleClientIds`. Two shapes: a PKCE code (verifier of 43–128 characters, non-empty redirect URI), or an Android Authorization API server auth code (`code_verifier` and `redirect_uri` both `""`, `client_id` the web client), redeemed with the web client's secret and `redirect_uri=""`. Applies the allowlist and returns `{device_session, access_token, expires_in}` |
| `POST /api/auth/device/logout` *(device sessions)* | `Authorization: Device`, rate limit | Ends that device's session. Revokes the refresh token at Google when it was issued to an Android client; one issued to the web client is only forgotten, because revoking it would sign the browser out too |
| `POST /api/auth/pair/start` *(device pairing)* | rate limit; no credential | Body optional `{name}` (the device's name, cleaned to 40 characters). Starts a pairing that lives 10 minutes in memory (at most 64 at once, else `503 busy`). Returns `{code, poll_secret, path, expires_in, interval}`: `code` is `XXXX-XXXX` from 28 symbols, `path` is `/pair?code=…` for the QR code, `poll_secret` is for polling only and never shown |
| `POST /api/auth/pair/poll` *(device pairing)* | the poll secret is the credential | Body `{poll_secret}`. `{status: "pending"}` until approved, then once `{status: "approved", device_session, access_token, expires_in}`: a device session of the web client around the approving browser's refresh token. Unknown, expired or already collected: `400 expired` |
| `GET /pair?code=` *(device pairing)* | none | A standalone HTML page (no script, `frame-ancestors 'none'`) with a form that posts the code to `/api/auth/pair/approve` |
| `POST /api/auth/pair/approve` *(device pairing)* | `Origin` naming this host, the `tgd_session` cookie, the allowlist, rate limit | Form body `code=`. Approves that pairing with the browser session's refresh token and answers an HTML page; `401` page without a session, `400` page for an unknown code |
| `GET /privacy` | none | The privacy policy (static HTML) the Play listings link to. A route of its own, never the SPA fallback |
| `POST /api/cast/tickets` | strict, Bearer Google token; *(device sessions)* or no `Origin` header at all and a Bearer that passes the `/api/remote/ticket` identity check (our client, `drive.readonly`, allowlist) | Mints a ticket `c1\|grant\|file\|exp` (4 h) and a renew key |
| `POST /api/cast/tickets/renew` | strict, Bearer, renew key in the body | Pushes a fresh token behind the grant |
| `POST /api/cast/tickets/revoke` | strict | Drops the grant |
| `POST /api/remote/ticket` | strict, Bearer (tokeninfo `aud`/`azp`, `drive.readonly` scope, expiry, then `about.permissionId`, then the allowlist) | A 60 s HMAC ticket `userKey\|exp` |
| `GET /api/remote/hub` | strict; ticket in `?access_token=` or Bearer | WebSocket, see [remote-protocol.md](remote-protocol.md) |
| `GET /api/discover/status` | Bearer, identified | Fetcher budget and state |
| `GET /api/discover/bandcamp/releases?url&refresh` | Bearer, identified | A label or artist's releases, through the polite fetcher |
| `GET /api/discover/bandcamp/release?url` | Bearer, identified | One release's tracks |
| `GET /api/discover/discogs/lookup?artist&title&release` | Bearer, identified | Discogs search and ranking (optional `Discogs token=`) |
| `GET /api/discover/soundcloud/find?url\|artist&title&uploader` | Bearer, identified | SoundCloud oEmbed |
| `GET /api/spotify/config` | none | `{available: bool}`: true when `Spotify:ClientId`, `ClientSecret`, `RedirectUri` and `StoreDatabase` are configured, with `AuthSession:CookieSecret` and `RemoteAuth:TicketSecret`. Every other Spotify route answers `503 spotify_unavailable` without them |
| `GET /api/spotify/status` | Bearer, identified | `{connected, expires_at}` for this Google account's Spotify connection. Asks Spotify nothing |
| `POST /api/spotify/connect` | *spotify origin*; Bearer, identified; rate limit | Starts a sign-in (10 minutes, in memory, at most 32, else `503 busy`). Returns `{authorize_url, poll_secret, code, expires_in, interval}`; `code` is the six-digit number the confirmation page shows. A browser also gets the `tgd_spotify_link` cookie |
| `GET /api/spotify/callback?state&code\|error` | the `state` of a sign-in in progress; rate limit | Spotify's redirect, answered with an HTML page. The browser that started the sign-in finishes it at once; any other gets a page with the six-digit number and a form |
| `POST /api/spotify/approve` | `Origin` naming this host, rate limit | That form. Exchanges the code and stores the connection, as the callback does in the browser that started the sign-in |
| `POST /api/spotify/collect` | *spotify origin*; Bearer, identified | Body `{poll_secret}`. `{status: "pending" \| "connected" \| "failed", reason?}`, `reason` one of `denied`, `exchange_failed`, `store_unavailable`, `expired` |
| `POST /api/spotify/disconnect` | *spotify origin*; Bearer, identified | Ends the connection for every browser and device of this Google account. `204` |
| `GET /api/spotify/playlists?offset` | Bearer, identified; a Spotify connection | `{page: {items, total, next}}`, 50 at a time |
| `POST /api/spotify/playlist?offset` | same, and *spotify origin* | Body `{id}`: one playlist's tracks, 100 at a time. The id is in the body so that no request log holds it |
| `GET /api/spotify/liked?offset` | same | Liked tracks, 50 at a time |
| `GET\|HEAD /api/proxy/discover/bandcamp/{trackId}?release&probe` | same-site, `drive_token` cookie or Bearer, identified | A 302 to Bandcamp's stream CDN; with `probe=1`, a 200. With Bearer (the Android app), a 200 with the CDN address as `{"url"}`, `no-store` |

**Spotify** ([ADR 20261222-46](../decisions/20261222-46-spotify-playlists.md)). *Spotify origin*: an `Origin`, when there is one, must name our
host; the Android app sends none. The Spotify connection is Spotify's refresh token, sealed, in one Firestore document per Google account
(`spotify_connections/{user key}`: `sealed` and `expires`, or `ended` and `expires` after it ended), valid 180 days from the sign-in. Only the
verified Google identity selects it. A `tgd_spotify` cookie or `X-Spotify-Session` header from before 2026-12-26 is carried over by `status` and
the list routes if it is this account's and no connection exists or ended since it was made; the cookie is then deleted.
Answers are `no-store`, and nothing Spotify sends is kept or logged. The list routes refuse with `{error, retry_after?}`: `409 not_connected`
or `reconnect` (the grant ended), `403 spotify_forbidden`, `404 not_found`, `429 quota` or `rate_limited`, `502 upstream`, `503 store_unavailable` (also
from `status` and `disconnect`: it is not known whether there is a connection).

The Discogs and SoundCloud rows are served from `Discover/CrateEndpoints.cs`, the rest of `/api/discover/*` from `DiscoverEndpoints.cs`.

Corrected against the C# on 2026-12-20, while porting: `logout` is rate limited (it was missing here), and the Bandcamp
audio route does not allow the Cast receiver's origin (it was listed as loose).
