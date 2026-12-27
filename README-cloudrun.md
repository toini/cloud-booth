# Google Cloud Run Deployment

The service, its address and its image are still called `traktor-google-drive`, the project's old name:
[ADR 20261224-58](docs/decisions/20261224-58-cloud-booth-name.md) says why.

> **Status: live on the Rust server** since 2026-12-20, revision `traktor-google-drive-00101-saj` (since 2026-12-27, one Spotify connection per person), image
> `gcr.io/traktor-toni-2025/traktor-google-drive:rust-4a03380` ([ADR 20261220-17](docs/decisions/20261220-17-rust-rewrite.md),
> "Strangler"). The last .NET revision, `traktor-google-drive-00056-4h2`, still exists in Cloud Run as a rollback target; its code is in git
> history (the .NET projects were deleted after the cutover).
>
> Billing history: the service was down from ~2026-07-26 to 2026-08-16 with `500 The request failed because billing is
> disabled for this project`. Attaching a new billing account (`01759C-104BC6-B5FBF4`) was not enough on its own: it kept
> returning `429 Rate exceeded` with `no available instance` until a new revision was forced. See the note in
> [README.md](README.md).

The container is the axum server (`crates/server`) serving the Dioxus web build plus the API, the Drive and Cast stream
proxies and the remote WebSocket hub, on port 8080. There is no nginx.

## 1. Prerequisites

- Google Cloud project with **billing enabled** and the Cloud Build API on
- [gcloud CLI](https://cloud.google.com/sdk/docs/install), authenticated as the account that owns `traktor-toni-2025`
  (pass `--account` when it is not the active one)
- `dx` (dioxus-cli 0.7), the `wasm32-unknown-unknown` target and the `wasm-bindgen` CLI at the version in `Cargo.lock`
  (`cargo install wasm-bindgen-cli --version 0.2.130`, for the DJ engine's `crates/dj-web`), for the web build. No local Docker is needed.

## 2. Build

```bash
crates/app/build-web.sh          # release web build into target/dx/app/release/web/public, JS glue included
export TAG=$(git rev-parse --short HEAD)
gcloud builds submit --project traktor-toni-2025 \
  --config cloudbuild.yaml --substitutions=_TAG=$TAG
```

Cloud Build builds the [`Dockerfile`](Dockerfile) on amd64: the server is compiled there, and the web build from
your machine is copied in (WASM and JS do not depend on the build machine). [`.gcloudignore`](.gcloudignore) keeps the
upload to the Rust workspace and that one directory of `target/`; commit first so the tag names what was built. The
image is `gcr.io/traktor-toni-2025/traktor-google-drive:rust-$TAG`.

## 3. Deploy: no traffic first

Change only the image. The service's env vars, Secret Manager references, `maxScale=1`, session affinity and the
3600 s timeout carry over from the current template. Never use `--set-env-vars` or `--set-secrets`, which replace the
whole set; use `--update-env-vars` / `--update-secrets`.

```bash
gcloud run deploy traktor-google-drive --project traktor-toni-2025 --region europe-north1 \
  --image gcr.io/traktor-toni-2025/traktor-google-drive:rust-$TAG --no-traffic --tag rust
```

Smoke-test the tagged URL the command prints (`https://rust---traktor-google-drive-mulgdizrhq-lz.a.run.app`): `/`,
`/privacy`, `/api/auth/config` (`{"codeFlow":true}`), `POST /api/auth/device/code` with `{}` (400, not 404 or 405),
`/api/discover/status` without a token (401), `/dj/tgd_dj_web_bg.wasm` (200, `application/wasm`: the DJ engine), and the app booting to
its sign-in screen. Google sign-in only works on
origins authorized for the OAuth client (GCP project `gdrive-toni-268419`), so test sign-in on the main URL after the move.

Then move traffic, and keep the previous revision's name for rollback. The first command is the test gate: it waits for the
suite's run of that commit on `master`, and traffic moves only if it passed. A rollback needs no gate. If GitHub started no run for the commit, start one with
`gh workflow run rust.yml --ref master`, which tests the newest commit of `master`; an older one can't get a run any more.

```bash
scripts/require-suite.sh $TAG && \
gcloud run services update-traffic traktor-google-drive --project traktor-toni-2025 --region europe-north1 \
  --to-revisions=<new revision>=100
# rollback
gcloud run services update-traffic traktor-google-drive --project traktor-toni-2025 --region europe-north1 \
  --to-revisions=<previous revision>=100
```

## 4. Configuration

The server reads configuration the way ASP.NET did: an env var `Section__Key` is the key `Section:Key`, case-insensitive
(`crates/server/src/config.rs`). Live values:

| Setting | Source | What it is |
|---|---|---|
| `GoogleOAuth__ClientSecret` | secret `traktor-google-oauth-client-secret` | The web client's secret: the code flow and server auth codes from Android |
| `AuthSession__CookieSecret` | secret `traktor-auth-cookie-secret` | Seals the `tgd_session` cookie and device sessions (32+ chars). Same key as .NET, so sessions carried over |
| `RemoteAuth__TicketSecret` | secret `remote-ticket-secret` | Signs remote and cast tickets |
| `Spotify__ClientId`, `Spotify__RedirectUri` | env | The Spotify developer app's client id, and `https://traktor-google-drive-194132977379.europe-north1.run.app/api/spotify/callback`, which must be on its list of redirect URIs ([ADR 20261222-46](docs/decisions/20261222-46-spotify-playlists.md)). Without all four `Spotify__*` values nothing of Spotify shows |
| `Spotify__ClientSecret` | secret `spotify-client-secret` | That app's client secret |
| `Spotify__StoreDatabase` | env | `projects/traktor-toni-2025/databases/(default)`: the Firestore database with each person's sealed Spotify connection (below) |
| `RemoteAuth__AllowedUsers` | env | Who may sign in (emails or Drive permission ids) |
| `RemoteAuth__GoogleClientIds` | unset | Accepted token audiences, `;`-separated. Unset means the web client only; when set it replaces that, so list the web client too |

The web client id is built in (`DEFAULT_GOOGLE_CLIENT_ID` in `crates/server/src/auth/identity.rs`); `GoogleOAuth__ClientId`
overrides it. `RUST_LOG` sets the log filter (default `info`). Other keys (the Discover fetchers' budgets, the auth rate
limit) have defaults in code: `grep -rn '"[A-Z][a-zA-Z]*:' crates/server/src` lists them.

### The Firestore database

It holds only `spotify_connections` ([ADR 20261222-46](docs/decisions/20261222-46-spotify-playlists.md), amendment 2026-12-26). The service's
own account reads and writes it with the Editor role it already has. Made once:

```bash
gcloud services enable firestore.googleapis.com --project traktor-toni-2025
gcloud firestore databases create --location=europe-north1 --type=firestore-native --project traktor-toni-2025
# deletes a document when its `expires` has passed
gcloud firestore fields ttls update expires --collection-group=spotify_connections --enable-ttl --project traktor-toni-2025
```

A new revision logs `The connection store answers` when it starts. Look for that line before moving traffic. Changing
`RemoteAuth__TicketSecret` renames everyone's document, so everyone connects Spotify again.

## 5. Troubleshooting

| Symptom | Cause |
|---|---|
| `500` + "billing is disabled" | The GCP project has no active billing account. |
| `503` "not available yet" | Same root cause — Cloud Run cannot start the revision. |
| Container starts then exits | Check the port (`$PORT`, 8080) and the startup log line `starting`. |
| Sign-in and playback fail, page loads | The image was built without `build-web.sh`'s JS glue (a bare `dx build`). |
| Spotify pages say the connection could not be looked up | Firestore refused or did not answer: look for `The connection store` in the logs. |
| `gcloud builds submit` PERMISSION_DENIED right after enabling the API | Wait a minute and retry. |

Logs:

```bash
gcloud logging read \
  'resource.type="cloud_run_revision" AND resource.labels.service_name="traktor-google-drive"' \
  --project traktor-toni-2025 --limit 30 --freshness=1d
```
