# The project is called Cloud Booth, and what people are signed in through keeps its old name

Date: 2026-12-24

## Status

**Accepted** 2026-12-24: Toni asked to "rename repo and everything to cloud booth".

## Context

- The app has called itself Cloud Booth since its Android packages got their names. The repository, the docs and some texts still said
  `traktor-google-drive`. "Traktor" is Native Instruments' product.
- Parts of the old name are not labels. The live address is built from the Cloud Run service's name, and it is inside installed apps, in
  Spotify's list of redirect URIs and in the Google sign-in client's allowed origins. The sign-in keys are derived from strings that hold the old name.

## Options considered

| Option | Cost | What it gives up |
|---|---|---|
| Rename names and texts, keep what sign-in and installed apps depend on | A small change and a repository rename | The old name stays in the address and in some code |
| Rename the Cloud Run service too | A new service, an app release on every device, new Spotify and Google sign-in settings, everyone signs in again | A working address, for another `run.app` one |
| Rename the service later, together with a domain of our own | As above, once | The old address until then |

## Decision

1. The name is **Cloud Booth** in texts, docs and project names, and `cloud-booth` where a name has to be an identifier.
2. The GitHub repository is `toini/cloud-booth`. GitHub redirects the old address, so **no repository may be created under the old
   name**: that would end the redirect.
3. "Traktor" stays where it means the DJ program: the collection, its cue points, its colours.
4. These keep the old name on purpose:

| What | Why |
|---|---|
| Cloud Run service `traktor-google-drive`, its address, its image, the GCP project | Installed apps (`PROD_SERVER`), Spotify, Google sign-in and the Play listings hold the address. The image is named after the service |
| `traktor-google-drive/session-cookie/v1/…` and `traktor-google-drive/cast-ticket/v1` (`cookie.rs`, `cast.rs`) | They derive the keys: a new string ends every sign-in and every cast ticket |
| `tgd_session`, `tgd_spotify`, the `localStorage` keys, the secrets' names | A new name loses the sign-in or the settings |
| `tgd-*` crates, `dev.tgd.*` Kotlin packages, the `tgd-android-release` account | Not shown to anyone. Android and Play refer to some of them by name |
| `traktor` colour scheme, `.traktor-logo`, `traktor-theme.css` | The scheme is a saved setting; the e2e suite uses the class |
| `TraktorGoogleDrive…` paths in comments, and merged ADRs | They point at the .NET code in git history |

5. The address changes only together with a domain, in its own ADR.

## Consequences

- Everyone stays signed in, and installed apps keep working.
- Google's warning before sign-in still shows the old address ([ADR 20261220-83](20261220-83-unverified-app-warning.md)).
- Clones with the old remote keep working through the redirect.
