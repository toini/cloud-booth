import { defineConfig } from '@playwright/test';

// The Android app itself, on an emulator (docs/specs/feature-tests.md). Playwright drives its WebView over the
// DevTools socket, and adb covers what the page cannot see: the media session, the audio output, keys and windows.
//
//   ANDROID_SERIAL=emulator-5580 npx playwright test --config playwright.android.config.ts
//
// ANDROID_APK is the build under test: a debuggable one (the WebView's socket and the development sign-in need it).
// One run drives one emulator. To test two at once, start two runs with ANDROID_E2E_PORTs at least 7 apart.
const PORT = Number(process.env.ANDROID_E2E_PORT ?? 5401);
const DRIVE_PORT = PORT + 1;
const GOOGLE_PORT = PORT + 2;
const SPOTIFY_PORT = PORT + 3;
/** The server itself. The app talks to PORT, where google-front.mjs passes on what Google's front end would. */
const SERVER_PORT = PORT + 5;
const FIRESTORE_PORT = PORT + 6;
const SPOTIFY = `http://127.0.0.1:${SPOTIFY_PORT}`;
// The specs run in a worker process, which inherits these.
process.env.ANDROID_E2E_SERVER_PORT = String(PORT);
process.env.ANDROID_E2E_DRIVE_PORT = String(DRIVE_PORT);
process.env.ANDROID_E2E_GOOGLE_PORT = String(GOOGLE_PORT);
process.env.ANDROID_E2E_FIRESTORE_PORT = String(FIRESTORE_PORT);
process.env.ANDROID_E2E_STORE_PORT = String(PORT + 4);
/** The two tokens fake-google.mjs hands out in turn, so that a renewal changes the token. */
const TOKENS = ['fixture-access-token', 'renewed-access-token'];

export default defineConfig({
  testDir: './android',
  // The car is an app of its own, on a car emulator: ANDROID_DEVICE=car, with its APK.
  ...(process.env.ANDROID_DEVICE === 'car' ? { testMatch: 'car.spec.ts' } : { testIgnore: 'car.spec.ts' }),
  globalSetup: './android/global-setup.ts',
  outputDir: `test-results/android-${process.env.ANDROID_SERIAL}`,
  timeout: 120_000,
  expect: { timeout: 20_000 },
  // One device, one app: nothing to run side by side.
  fullyParallel: false,
  workers: 1,
  reporter: process.env.CI ? [['github'], ['list']] : [['list']],
  webServer: [
    {
      command: 'node fake-drive.mjs',
      port: DRIVE_PORT,
      reuseExistingServer: false,
      env: { FAKE_DRIVE_PORT: String(DRIVE_PORT), FAKE_DRIVE_TOKEN: TOKENS.join(',') },
    },
    {
      command: 'node fake-google.mjs',
      port: GOOGLE_PORT,
      reuseExistingServer: false,
      env: { FAKE_GOOGLE_PORT: String(GOOGLE_PORT) },
    },
    {
      command: 'node fake-spotify.mjs',
      port: SPOTIFY_PORT,
      reuseExistingServer: false,
      env: { FAKE_SPOTIFY_PORT: String(SPOTIFY_PORT) },
    },
    {
      command: 'node fake-firestore.mjs',
      port: FIRESTORE_PORT,
      reuseExistingServer: false,
      env: { FAKE_FIRESTORE_PORT: String(FIRESTORE_PORT) },
    },
    {
      command: 'node google-front.mjs',
      port: PORT,
      reuseExistingServer: false,
      env: { FRONT_PORT: String(PORT), SERVER_PORT: String(SERVER_PORT) },
    },
    {
      command: 'cd ../.. && cargo run --release --locked -p server',
      port: SERVER_PORT,
      reuseExistingServer: false,
      timeout: 900_000,
      env: {
        PORT: String(SERVER_PORT),
        // The app brings its own pages; the server only has to start.
        STATIC_DIR: 'crates/app/assets',
        ASPNETCORE_ENVIRONMENT: 'Development',
        RemoteAuth__FakeUsers: TOKENS.map((t) => `${t}=toni`).join(';'),
        RemoteAuth__AllowedUsers: 'toni',
        RemoteAuth__TicketSecret: 'e2e-only-ticket-secret-0123456789abcdef',
        // Pairing needs the code flow: the browser that approves has a session around a Google grant.
        GoogleOAuth__ClientSecret: 'fake-client-secret',
        GoogleOAuth__TokenEndpoint: `http://127.0.0.1:${GOOGLE_PORT}/token`,
        GoogleOAuth__RevokeEndpoint: `http://127.0.0.1:${GOOGLE_PORT}/revoke`,
        AuthSession__CookieSecret: 'e2e-cookie-secret-that-is-at-least-32-characters',
        AuthSession__RateLimitPerMinute: '600',
        Spotify__ClientId: 'fake-spotify-client',
        Spotify__ClientSecret: 'fake-spotify-secret',
        Spotify__RedirectUri: `http://localhost:${PORT}/api/spotify/callback`,
        Spotify__AuthorizeEndpoint: `${SPOTIFY}/authorize`,
        Spotify__TokenEndpoint: `${SPOTIFY}/token`,
        Spotify__ApiBase: `${SPOTIFY}/v1`,
        Spotify__StoreDatabase: 'projects/fake/databases/(default)',
        Spotify__StoreEndpoint: `http://127.0.0.1:${FIRESTORE_PORT}`,
        Drive__FilesEndpoint: `http://127.0.0.1:${DRIVE_PORT}/drive/v3/files`,
      },
    },
  ],
});
