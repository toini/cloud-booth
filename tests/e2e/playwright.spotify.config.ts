import { defineConfig, devices } from '@playwright/test';

// Spotify (ADR 20261222-46) with its accounts service and Web API replaced by fake-spotify.mjs, and the store its
// connections are kept in by fake-firestore.mjs. Every other suite runs without a Spotify client, so they also cover "off".
export const PORT = Number(process.env.SPOTIFY_E2E_PORT ?? 5391);
export const FAKE_SPOTIFY_PORT = PORT + 1;
export const FAKE_FIRESTORE_PORT = PORT + 2;
const FAKE = `http://localhost:${FAKE_SPOTIFY_PORT}`;

export default defineConfig({
  testDir: '.',
  testMatch: /spotify\.spec\.ts/,
  testIgnore: 'android/**',
  timeout: 60_000,
  expect: { timeout: 20_000 },
  fullyParallel: false,
  workers: 1,
  reporter: process.env.CI ? [['github'], ['list']] : [['list']],
  use: {
    baseURL: `http://localhost:${PORT}`,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
  webServer: [
    {
      command: 'node fake-spotify.mjs',
      url: `${FAKE}/__control/state`,
      reuseExistingServer: false,
      env: { FAKE_SPOTIFY_PORT: String(FAKE_SPOTIFY_PORT) },
    },
    {
      command: 'node fake-firestore.mjs',
      url: `http://localhost:${FAKE_FIRESTORE_PORT}/__control/state`,
      reuseExistingServer: false,
      env: { FAKE_FIRESTORE_PORT: String(FAKE_FIRESTORE_PORT) },
    },
    {
      command: 'cd ../.. && crates/app/build-web.sh && cargo run --release -p server',
      url: `http://localhost:${PORT}`,
      reuseExistingServer: false,
      // A cold dx release build takes minutes.
      timeout: 900_000,
      env: {
        PORT: String(PORT),
        STATIC_DIR: 'target/dx/app/release/web/public',
        ASPNETCORE_ENVIRONMENT: 'Development',
        AuthSession__CookieSecret: 'e2e-cookie-secret-that-is-at-least-32-characters',
        AuthSession__RateLimitPerMinute: '600',
        RemoteAuth__FakeUsers: 'fixture-access-token=toni;other-user-token=robin',
        RemoteAuth__AllowedUsers: 'toni;robin',
        RemoteAuth__TicketSecret: 'e2e-only-ticket-secret-0123456789abcdef',
        Spotify__ClientId: 'fake-spotify-client',
        Spotify__ClientSecret: 'fake-spotify-secret',
        Spotify__RedirectUri: `http://localhost:${PORT}/api/spotify/callback`,
        Spotify__AuthorizeEndpoint: `${FAKE}/authorize`,
        Spotify__TokenEndpoint: `${FAKE}/token`,
        Spotify__ApiBase: `${FAKE}/v1`,
        Spotify__StoreDatabase: 'projects/fake/databases/(default)',
        Spotify__StoreEndpoint: `http://localhost:${FAKE_FIRESTORE_PORT}`,
      },
    },
  ],
});
