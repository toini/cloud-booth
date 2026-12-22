import { defineConfig, devices } from '@playwright/test';

// The code flow with a server-held refresh token (ADR 20261101-38). It needs
// /api/auth/* switched on: a client secret and
// a cookie secret (both fakes), and Google's token endpoint replaced by
// fake-google.mjs. The host refuses that endpoint seam outside Development.
//
// Every other suite runs with the code flow off, so it also covers the fallback.
export const PORT = Number(process.env.AUTH_E2E_PORT ?? 5381);
export const FAKE_GOOGLE_PORT = PORT + 1;

const env = {
  ASPNETCORE_ENVIRONMENT: 'Development',
  GoogleOAuth__ClientSecret: 'fake-client-secret',
  GoogleOAuth__TokenEndpoint: `http://localhost:${FAKE_GOOGLE_PORT}/token`,
  GoogleOAuth__RevokeEndpoint: `http://localhost:${FAKE_GOOGLE_PORT}/revoke`,
  AuthSession__CookieSecret: 'e2e-cookie-secret-that-is-at-least-32-characters',
  RemoteAuth__FakeUsers: 'fixture-access-token=toni;renewed-access-token=toni;other-user-token=mallory',
  RemoteAuth__AllowedUsers: 'toni',
  // Every request here comes from one address; the server's unit tests cover the limit itself.
  AuthSession__RateLimitPerMinute: '600',
};


const server = {
  command: 'cd ../.. && crates/app/build-web.sh && cargo run --release -p server',
  env: { ...env, PORT: String(PORT), STATIC_DIR: 'target/dx/app/release/web/public' },
};

export default defineConfig({
  testDir: '.',
  testMatch: /auth-session\.spec\.ts/,
  testIgnore: 'android/**',
  timeout: 120_000,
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
      command: 'node fake-google.mjs',
      url: `http://localhost:${FAKE_GOOGLE_PORT}/__control/state`,
      reuseExistingServer: false,
      env: { FAKE_GOOGLE_PORT: String(FAKE_GOOGLE_PORT) },
    },
    {
      command: server.command,
      url: `http://localhost:${PORT}`,
      reuseExistingServer: false,
      // A cold dx release build takes minutes.
      timeout: 900_000,
      env: server.env,
    },
  ],
});
