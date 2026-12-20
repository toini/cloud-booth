# Remove "Google hasn't verified this app" from sign-in

Date: 2026-12-20

## Status

**Accepted 2026-12-20: option A, keep as is.** Toni chose to keep `drive.readonly` and let friends click through the warning.
F (recommended below) and B stay on record in case that changes. Builds on the server-held refresh token
([20261101-38](20261101-38-server-refresh-token.md)) and device sessions ([20261220-52](20261220-52-device-sessions.md)).

## Context

- Sign-in at the Cloud Run URL shows "Google hasn't verified this app … Go to traktor-google-drive-….run.app (unsafe)".
- Every client asks for the same two scopes:
  - `https://www.googleapis.com/auth/drive.readonly`, which Google classes as **restricted**;
  - `https://www.googleapis.com/auth/drive.appdata` (Discover's event log, ADR 20261025-54 §8), which is **non-sensitive**.

  The clients are `TraktorGoogleDrive/wwwroot/auth.js` (`SCOPE`), `TraktorGoogleDrive.Server/Remote/RemoteAuth.cs`
  (`DriveReadonlyScope`, which the allowlist requires) and `crates/server/src/auth/identity.rs` (`DRIVE_READONLY_SCOPE`). No
  Kotlin code requests scopes yet, so whatever is chosen here also applies to the native sign-in when it lands
  ([Drive scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)).
- The web OAuth client `219145501841-n6pk…` lives in GCP project `gdrive-toni-268419` ("GDrive-Toni"), not in `traktor-toni-2025`.
  ADR 20261220-52 puts the Android client in `traktor-toni-2025`. Each project has its own consent screen, so as planned there
  would be **two** apps to verify.
- **The consent screen state is not readable from the CLI.** The only gcloud command, `gcloud iap oauth-brands`, covers internal
  brands only and is being shut down in 2026. Inferred state, for Toni to confirm: **External, In production, unverified**,
  restricted scope pending. Two things point to it:
  - the "(unsafe)" click-through, which Google shows in production to apps with fewer than 100 users;
  - ADR 20261101-38 needs refresh tokens that outlive 7 days, which is impossible in Testing.
- The app reads the **whole Drive**. The collection is found by name. `DriveService.Index.cs` lists every audio file and
  every folder, then follows the `changes` feed. Without the index, tracks are found by name queries (`DriveService.cs`).
  Friends' libraries can sit in any folder.
- Sign-in is limited to an allowlist (`RemoteAuth__AllowedUsers`), so there will be fewer than 100 users.

### What Google says

| Fact | Source |
|---|---|
| Restricted scopes need brand verification plus a use-case review, a demo video, limited-use compliance and an **annual** CASA security assessment (assurance level AL1 or AL2, revalidated every year). Google publishes no cost; a quote comes from the assessor. | [13464321](https://support.google.com/cloud/answer/13464321), [13465431](https://support.google.com/cloud/answer/13465431) |
| Restricted Drive scopes are allowed only for backup and sync, productivity and education, or reporting and security apps. A music player is at best a stretch under "productivity", so the review could refuse it at any price. | [api-specific-auth](https://developers.google.com/workspace/drive/api/guides/api-specific-auth) |
| Brand verification needs a homepage on a verified domain you own and a privacy policy linked from it. The homepage cannot be just a login page. `run.app` is a shared Google suffix that we cannot verify, so a custom domain is a prerequisite. A domain on its own removes nothing. | [10311615](https://support.google.com/cloud/answer/10311615) |
| Apps that use only non-sensitive scopes do not have to be verified. | [13463073](https://support.google.com/cloud/answer/13463073) |
| An app with fewer than 100 users skips verification, but its users click through the unverified screen. Testing also shows the screen, and its grants (refresh tokens included) expire after 7 days. | [13464323](https://support.google.com/cloud/answer/13464323), [15549945](https://support.google.com/cloud/answer/15549945) |
| "Personal mode": only the creator's account, no verification, no warning. It is one-way and cannot be shared. | [13464323](https://support.google.com/cloud/answer/13464323) |
| `drive.file` (non-sensitive) covers files the user opens with the app or picks in Google Picker. Google's docs do not say that picking a **folder** shares its children. Two independent 2026 tests say it does not: a picked folder lists empty, and only individually picked files are readable. These are third-party reports, not Google docs. | [api-specific-auth](https://developers.google.com/workspace/drive/api/guides/api-specific-auth), [calibre-cloud#156](https://github.com/shitikanth/calibre-cloud/issues/156), [uppy#6385](https://github.com/transloadit/uppy/pull/6385) |

## Options considered

| Option | Cost | What it gives up |
|---|---|---|
| **A. Keep it as is.** In production, unverified, `drive.readonly`. | Nothing. | The warning stays. Friends click "Advanced → Go to … (unsafe)" once per grant. |
| **B. Verify `drive.readonly`.** | A domain (about €10–15 a year); a homepage and privacy policy on it; brand verification; a demo video; a CASA assessment **every year** (price on assessor quote); merging both OAuth clients into one project. Weeks of back and forth. | Money and yearly paperwork, and Google may still refuse a music player as a restricted-scope use case. |
| **C. `drive.file` + Google Picker.** | Code only: Picker on the web, and the Drive Picker or an equivalent on Android. | The whole-Drive index, the change feed and name lookups. A folder pick does not share its contents, so each person would have to pick **every audio file**, and pick again for each new track. Whether `collection.nml` keeps its file id when Traktor rewrites it is untested. That breaks "the app can still read the audio files". |
| **D. Back to Testing with listed test users.** | A console switch. | Test users still see a warning. Grants and refresh tokens die after 7 days, which breaks ADR 20261101-38's sessions and ADR 20261220-52's device sessions. |
| **E. Personal mode.** | A new project and client. | Only Toni can use it; friends are locked out for good. |
| **F. Share the music folder with a service account.** Each person shares their Traktor/music folder (Viewer) with a dedicated service account, for example `cloud-booth-reader@traktor-toni-2025.iam.gserviceaccount.com`. Sign-in asks only `openid email` and `drive.appdata` (all non-sensitive). The server reads Drive as the service account, keeping only files that belong to the signed-in person's share. | One service account and an architecture change. The index, collection lookup, audio proxy, cast tickets and waveform/prefetch fetches move behind the server, built in the Rust server rather than ported. Each person does a one-time share step. No money, no domain, no verification. | The server holds standing read access to every shared library, not only while someone is signed in, so per-person filtering becomes a security boundary. Direct browser-to-Drive fetches (`prefetch.js`, `waveform.js`) go through the server proxy, so more egress runs through Cloud Run. Not proven yet: it needs a spike with a test client to confirm the warning goes away with only non-sensitive scopes. |

## Decision

**Recommended: F**, built into the Rust server as part of the rewrite, with **A** in the meantime. F is the only option that
removes the warning, keeps folder-wide reading (new tracks included, because a folder share is inherited), and needs no money,
domain or yearly assessment. B is the fallback if Toni would rather pay to keep "sign in and go" with no share step for friends.

Toni chose **A** on 2026-12-20. Nothing here is implemented: every option except A and C changes a GCP resource, the auth model or the
consent screen. C is not recommended because it gives up reading the library.

## Consequences

- With F, `RemoteAuth`'s check for `drive.readonly` becomes a check for `drive.appdata` and identity only. Device sessions are
  unchanged apart from the scopes they request.
- With F, a person who stops sharing the folder cuts the app off from their library at once, independent of sign-in.
- With B, the Android client moves into the same project as the web client so that only one app is verified.
