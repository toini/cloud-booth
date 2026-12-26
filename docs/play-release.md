# Releasing on Google Play

The steps for the first Play release of both apps, done once in Play Console when the developer account exists, and the listing
texts. Why it works this way: [ADR 20261220-91](decisions/20261220-91-ota-updates.md) and its amendment of 2026-12-22.
The developer account itself is not named in the repo.

| App | Package | Form factor and track (API name) |
|---|---|---|
| Cloud Booth (phone, tablet, Google TV) | `io.github.toini.cloudbooth` | Phone/tablet, TV: internal testing (`internal`) |
| Cloud Booth for cars (Polestar 2, Android Automotive OS) | `io.github.toini.cloudbooth.car` | Android Automotive OS: its own internal testing (`automotive:qa`) |

## Once per app

1. **Create the app:** name as below, app (not game), free. Accept the Play App Signing terms: they allow our own key (step 2).
   Turn **automatic protection off**. Its installer check asks people whose copy didn't come from Play to get it there. Google
   documents it for the APKs Play generates, and doesn't say what happens to APKs we sign and install ourselves. If it comes back on
   for a release, choose "Turn off protection for this release".
2. **App signing, before the first release:** in the first internal-testing release, open App signing → "Change app signing key" →
   the "Export and upload" option for a Java keystore (Play Console's exact label may differ). Don't keep the Google-generated key.
   Play Console gives the PEPK tool that encrypts the key for upload. Our keystore is PKCS12; if PEPK refuses it, convert a
   temporary copy to JKS with `keytool -importkeystore`. Upload the key from Secret Manager (`tgd-android-upload-keystore`), alias
   `upload`. Its SHA-256 fingerprint is `DE:86:0B:6D:97:CC:81:97:E1:D9:81:A0:E3:EE:E0:8F:8D:5D:A0:04:9F:1F:DC:CA:81:CD:30:BB:A9:C4:C0:A1`:
   compare it with what Play shows. Doing this before any open-testing or production release keeps the sideloaded APKs updatable.
3. **Internal testing:** add a tester list holding the Google accounts of Toni's devices (the account on the TV and the car included),
   and copy the opt-in link.
4. **The car app only:** in Advanced settings → Form factors, add Android Automotive OS, accept the car review policy, then use Manage to
   pick the dedicated Android Automotive OS track. Upload the car AAB to that track's internal testing.
5. **Release rights for CI:** under Users and permissions, invite `tgd-android-release@traktor-toni-2025.iam.gserviceaccount.com`
   with "Release to testing tracks" for both apps. Then set the repository variable `PLAY_UPLOAD` to `true`, and every merge to
   `master` uploads both AABs (`.github/workflows/android-release.yml`).
6. **First rollout:** a never-published app takes only draft releases through the API (`scripts/play-upload.sh` falls back to a draft),
   so roll out the first release once by hand in Play Console.
7. **Store listing and App content:** the texts below. Privacy policy: `https://traktor-google-drive-194132977379.europe-north1.run.app/privacy`.
   Take the screenshots with a made-up library, never a real one. The phone app needs phone screenshots, and the TV form factor needs TV screenshots plus the 1280×720 banner. The car
   needs Android Automotive OS screenshots without any car maker's branding (at least 2 portrait and 2 landscape, sizes as Play Console
   states them).

## The first release, step by step

Do this for the car app on its Automotive OS internal-testing track, then for Cloud Booth on internal testing. The files are
`android/automotive/build/outputs/bundle/release/automotive-release.aab` and `target/android/cloud-booth-release.aab`, both signed
and built from the same `master` commit. The workflow's test gate doesn't cover a file uploaded by hand: run
`scripts/require-suite.sh <commit>` first, and upload only if it says the suite passed.

1. Open the track → Create new release. Under App signing choose "Change app signing key", then the "Export and upload" option for a
   Java keystore. Leave that page open: it links the PEPK tool and shows the encryption key for this app.
2. On the Mac, fetch the key into a private temporary directory: `K=$(mktemp -d)` and
   `eval "$(GCLOUD_ACCOUNT=<gmail account> scripts/fetch-upload-key.sh "$K")"`.
3. Export it with the command the page shows, with `--keystore="$K/upload.p12"`, `--alias=upload` and an `--output` inside `$K`.
   Let the tool ask for the password; never put it on the command line. Whether PEPK reads PKCS12 is untested: try it first with a
   throwaway keystore, and if it refuses, convert as in step 2 of the list above.
4. Upload the exported file on the page. Compare the app signing key's SHA-256 with the fingerprint above **before** going on.
5. Delete the temporary directory (`rm -rf "$K"`). Never copy anything from it into the repo, a log or a chat.
6. Upload the AAB. Its upload key is the same key, so Play accepts the signature. Check that automatic protection is off.
7. Release notes, Next, Save, then start the rollout to internal testing.
8. Install from the opt-in link on one device that already has the sideloaded APK. It must update in place and stay signed in; that
   proves the signing choice. If it refuses, stop before the other devices.

## Listing texts

**Cloud Booth** (phone, tablet, TV)

- Short description (80 characters at most): `Play your Traktor collection and recorded DJ sets from your Google Drive.`
- Full description:

  > Cloud Booth plays the music library you keep for Traktor straight from your own Google Drive: your tracks, your playlists and
  > the DJ sets you recorded, with their cue points. Nothing is uploaded anywhere else.
  >
  > Sign in once on the website, then pair this device by scanning the code it shows. Your phone, tablet or TV then plays the same
  > collection, and it keeps playing in the background.
  >
  > Cloud Booth is a personal project and reads your Drive read-only.

**Cloud Booth for cars** (Polestar 2 and other cars with Google built-in)

- Short description: `Your Traktor sets and playlists from Google Drive, in your car's media player.`
- Full description:

  > Cloud Booth brings the music library you keep for Traktor into your car: the DJ sets you recorded, your playlists and your
  > tracks, played straight from your own Google Drive through the car's media screen.
  >
  > Sign in by pairing: the car shows a code, and you approve it on the website from your phone. While driving, everything is
  > in the car's own media player and its voice search.
  >
  > Cloud Booth is a personal project and reads your Drive read-only.

## App content answers

- **Ads:** none.
- **App access:** sign-in by pairing with a website account on the server's allowlist. Reviewers get no account, so the app is
  internal testing only until a review account exists.
- **Data safety:** no data is shared with third parties. The app keeps a device session (an opaque sign-in value) on the device and
  sends it, over HTTPS, only to the app's own server. The server reads the person's Drive files to play them and stores nothing from
  them. If the person connects Spotify, the server stores that connection's token, sealed, until they disconnect or 180 days pass. No analytics, no crash reporting, no location.
- **Target audience:** 18 and over. **Content rating:** answer the questionnaire as a music player with no user-generated content.
