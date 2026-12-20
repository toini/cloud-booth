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
