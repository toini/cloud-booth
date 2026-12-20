# Device sessions: sign-in for the Android, TV and car apps

Date: 2026-12-20

## Status

**Proposed.** Part of the Rust rewrite ([20261220-17](20261220-17-rust-rewrite.md)). It extends the server-held refresh token
([20261101-38](20261101-38-server-refresh-token.md)) and reuses the cast media tickets ([20261025-71](20261025-71-cast-media-tickets.md)).

## Context

Today's auth assumes a browser on our origin:

- `IdentifyAsync` accepts one Google client ID as `aud`/`azp` (`RemoteAuth:GoogleClientId`).
- `/api/auth/*`, `/api/cast/tickets` and `/api/remote/*` require a same-origin `Origin` header. That only stops cross-site
  requests from browsers; a native client could send any `Origin`.
- `/api/auth/code` exchanges with `redirect_uri=postmessage`, which works only for a Google Identity Services popup.
- `tgd_session` is an HttpOnly cookie on `Path=/api/`. Logout revokes the whole Google grant, which signs out every device.

The phone, tablet, TV and car apps have no cookie jar shared with the web page, and the Media3 player needs a stream URL it can
fetch with no header.

## Decision

1. **A second OAuth client of type Android** in GCP `traktor-toni-2025`, alongside the web client. The server's allowed
   `aud` becomes a list (`RemoteAuth:GoogleClientIds`).
2. **`POST /api/auth/device/code`** takes `{code, code_verifier, redirect_uri, client_id}` from a native PKCE sign-in, exchanges it at
   Google's token endpoint, applies the allowlist, and returns `{device_session, access_token, expires_in}`.
   `device_session` is the same AES-GCM sealed `{rt, iat}` as `tgd_session`, with prefix `d1.` instead of `s1.` so that neither
   is accepted in the other's place. No `Origin` check applies here; the PKCE code is the proof.
3. **`POST /api/auth/token`** also accepts `Authorization: Device <device_session>` and answers like the cookie path. A device
   session slides to 180 days like the cookie.
4. **`POST /api/auth/device/logout`** revokes only that device's refresh token. That token is a separate grant, because Android
   clients get their own refresh tokens.
5. **Stream URLs for Media3** use the cast ticket route (`/api/proxy/cast/{id}?ticket=`), minted with the device's access token. There is
   never a Google token in a URL. ExoPlayer re-mints a ticket when it gets `X-Cast-Ticket: no-token`.
6. **On the device**, the `device_session` is kept in EncryptedSharedPreferences, with the key in Android Keystore. It is never logged.
7. **The car** signs in in its sign-in activity, the only place AAOS allows a WebView. It uses the system browser intent where the car supports one.

## Consequences

- The browser flow is unchanged.
- The server needs no database: a device session carries its refresh token sealed, as the cookie already does.
- If a phone is lost, its grant is revoked under Google Account → Security → Third-party access; the web stays signed in.
- The Android OAuth client is bound to the signing key's SHA-1, so debug and release builds each need their own registration.

## Implementation notes (2026-12-20, `crates/server`)

- The sealed `d1.` payload carries `cid`, the OAuth client the refresh token was issued to, besides `{rt, iat}`. A refresh must
  use that client, and an Android client has no secret.
- A device's `/api/auth/token` answer includes a resealed `device_session`, so a cookie-key rotation reaches devices the next time
  they refresh.
- `/api/auth/device/logout` shares the `/api/auth/*` rate limit.

## Implementation note (2026-12-20, cast tickets for native clients)

- §5 needs Media3 to mint cast tickets, but `POST /api/cast/tickets` was strict same-origin, which a native client cannot
  meet honestly. The guard now has two paths. With an `Origin` header nothing changed: it must name our host, and the
  Bearer is not looked up. With **no `Origin` header at all** (a browser always sends one on a POST), the Bearer must pass
  the same identity check as `/api/remote/ticket`: tokeninfo says it was issued to one of `RemoteAuth:GoogleClientIds`
  with `drive.readonly`, and the user is on the allowlist. Without that check, dropping the origin rule would have let
  the relay serve any Google token.
- `renew` and `revoke` stay strict. The Android client re-mints instead: on a `401` with `X-Cast-Ticket: no-token` its
  DataSource mints a fresh ticket with the device's current access token and retries once.
- `Drive:FilesEndpoint` is a Development-only seam (refused elsewhere, like `GoogleOAuth:TokenEndpoint`), so the
  emulator run can relay audio from a local fake Drive.

## Amendment 2026-12-20: Authorization API server auth code

The apps sign in with Google's Android Authorization API instead of a browser PKCE flow: Google's own account picker
and consent screen, which runs where a browser intent may not (the car), and no custom URI scheme, which new Android
OAuth clients no longer get by default. This changes §2, §4 and §7.

- **The code.** The app calls `AuthorizationClient.authorize` for `drive.readonly` only (Drive's `about` gives the
  email the allowlist needs) with `requestOfflineAccess(<web client id>)`, and gets a server auth code issued to the
  **web** client. The Android OAuth clients (one per package and signing-key SHA-1, §1) are still required: Google uses
  them to check the calling app, but the code and its refresh token belong to the web client.
- **`POST /api/auth/device/code`** takes the same body as before with `code_verifier` and `redirect_uri` both `""`
  and `client_id` the web client. The server redeems it with the web client's secret and `redirect_uri=""`, without a
  verifier, as Google's Android offline-access sample does. A PKCE code is still accepted as in §2; any other mix of
  an empty verifier or redirect URI is `400 invalid_request`, and so is a server auth code for any other client.
  The sealed `d1.` session records `cid` = the web client, so refreshes use its secret.
- **Logout (§4).** Google documents revocation as removing the grant ("Revocation removes all OAuth 2.0 scopes
  previously granted to a project"), and the browser's `tgd_session` refreshes under the same web-client grant. So
  `/api/auth/device/logout` revokes at Google only for sessions issued to an Android client. For a web-client session it
  drops the server's cached token and the device deletes its sealed session. Ending access everywhere stays under
  Google Account → Security → Third-party access, or the web app's own sign-out.
- **The car (§7)** uses the same API; there is no WebView or browser step.
- **`GET /privacy`** serves a static privacy policy page from the server binary, for the Play listings and the
  OAuth consent screen.
