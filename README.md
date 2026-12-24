# Cloud Booth

### 🎧 https://traktor-google-drive-194132977379.europe-north1.run.app

Web app (Rust: an axum server and a Dioxus UI) that reads a Traktor `collection.nml` from Google Drive
and streams the referenced audio files in the browser. Sign in with the Google
account that owns the collection; access is read-only.

## Live endpoint

| | |
|---|---|
| **URL** | <https://traktor-google-drive-194132977379.europe-north1.run.app> |
| Alias (legacy URL form) | <https://traktor-google-drive-mulgdizrhq-lz.a.run.app> |
| Platform | Google Cloud Run (managed) |
| GCP project | `traktor-toni-2025` (number `194132977379`) |
| Region | `europe-north1` |
| Service | `traktor-google-drive` (the project's old name, [kept on purpose](docs/decisions/20261224-58-cloud-booth-name.md)) |
| Container port | 8080 |
| Access | `--allow-unauthenticated` (public; the app gates itself with Google OAuth) |
| Live revision | See the status at the top of [README-cloudrun.md](README-cloudrun.md) |

No custom domain is mapped — the `*.run.app` URL above is the only address.

> The service scales to zero, so the first request after an idle period is a
> cold start. If it returns `429 Rate exceeded` / `no available instance` for
> more than a few minutes, force a new revision — that re-registers it with the
> serving layer:
>
> ```bash
> gcloud run services update traktor-google-drive --region europe-north1 \
>   --update-env-vars=REDEPLOY_TS=$(date +%Y%m%d%H%M%S)
> ```
>
> This was needed on 2026-08-16 after the GCP billing account was replaced: the
> revision reported `Ready: True` and all quotas were at default, but Cloud Run
> would not schedule an instance until a new revision was created.

Re-read it at any time with:

```bash
gcloud run services list --platform managed --project traktor-toni-2025
```

### Server-side surface

The container is the Rust server (`crates/server`, axum). Its main dynamic
endpoint is the Drive streaming proxy; everything else is the static Dioxus web
build, plus auth, device sessions and the remote-control hub
([docs/specs/api.md](docs/specs/api.md)):

```
GET /api/proxy/drive/{fileId}                 token from the drive_token cookie
GET /api/proxy/cast/{fileId}?ticket={ticket}  for a Cast device (no cookie)
POST /api/cast/tickets[/renew|/revoke]        the sender's ticket calls
```

The proxy re-issues `GET https://www.googleapis.com/drive/v3/files/{fileId}?alt=media`
with `Authorization: Bearer {token}` and forwards `Range` / `Content-Range`.
It exists only because `<audio src>` cannot attach an `Authorization` header.
No Google token is ever in a URL: see
[Cast media tickets](docs/decisions/20261025-71-cast-media-tickets.md).

## Casting to a TV

The Cast button in the top row sends playback to a Chromecast-built-in device
(Chrome or Edge only — the sender SDK is Chromium-only). Once connected, the
per-track play buttons drive the TV instead of this browser, and the casting bar
shows what is playing with transport and seek.

The Cast device fetches the audio itself, so it gets the *absolute* proxy URL and
the proxy must accept it — see
[docs/adr-001-tv-playback.md](docs/adr-001-tv-playback.md) for why
`www.gstatic.com` is allowed and what has not been verified against a real
television. The URL carries a ticket scoped to one file, and the sender keeps the
token behind it current on the server, so the TV keeps its URL across renewals
([Cast media tickets](docs/decisions/20261025-71-cast-media-tickets.md)).

## Deploy

Prod is built with Cloud Build from the `Dockerfile` and deployed as a no-traffic
revision first: see [README-cloudrun.md](README-cloudrun.md).

## Deploying to Google Cloud Run

See [README-cloudrun.md](README-cloudrun.md) for build, push and deploy steps,
including the billing/cold-start failure modes this service has actually hit.

## Tests

End-to-end tests drive the real app in Chromium with the Google Drive API
mocked, so they need no Google account and no network. CI
(`.github/workflows/rust.yml`) runs all four configs against the Rust server
(`E2E_SERVER=rust`) on every pull request, next to the Rust checks and the
Android builds:

```bash
cd tests/e2e
npm install
npx playwright install chromium
npx playwright test              # the suite
npx playwright test screenshots  # writes tests/e2e/screenshots/
```

The harness seeds `sessionStorage.access_token` directly and intercepts every
`googleapis.com` call plus the audio proxy — see `tests/e2e/drive-mock.ts`. The
fixture in `tests/e2e/fixtures/collection.nml` is shaped to the parser's exact
path-normalisation rules; the comment at the top of that file explains why.

The suite runs against the Rust server and the Dioxus web build, which the
Playwright config builds and starts itself (a cold build takes minutes).

Rust unit and endpoint tests cover parsing, discovery (the Bandcamp and Discogs
parsers on recorded answers in `tests/fixtures/discover/`), auth, tickets and
the remote hub. No test calls a store or Google:

```bash
cargo test --workspace
tests/server/proxy-origin.sh     # the proxy's origin and Cast ticket checks against a running server
```

`node` is not on `PATH` by default on this machine (nvm is loaded with
`--no-use`), so prefix commands with:

```bash
export PATH="$HOME/.nvm/versions/node/$(cat ~/.nvm/alias/default)/bin:$PATH"
```
