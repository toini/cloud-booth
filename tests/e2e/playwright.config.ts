import { defineConfig, devices } from '@playwright/test';

// A port of its own. 5048 is the launchSettings default, so a hand-started dev
// server or a second agent running this same suite would fight over it — which
// produced servers dying mid-run and a different set of failures every time.
const PORT = Number(process.env.E2E_PORT ?? 5049);

// The Dioxus build of crates/app, served by crates/server (ADR 20261220-17).
const server = {
  command:
    'cd ../.. && crates/app/build-web.sh && cargo run --release -p server',
  // dx's web output; relative to the repository root, where the server runs.
  env: { PORT: String(PORT), STATIC_DIR: 'target/dx/app/release/web/public' },
};

export default defineConfig({
  testDir: '.',
  // Remote control, the code flow and Spotify need server settings of their own:
  // playwright.remote.config.ts, playwright.auth.config.ts and playwright.spotify.config.ts. android/ needs an emulator:
  // playwright.android.config.ts.
  testIgnore: ['android/**', /(remote.*|auth-session|spotify)\.spec\.ts/],
  // A cold WASM boot takes seconds; the default 5s expect timeout is too tight.
  timeout: 90_000,
  expect: { timeout: 20_000 },
  fullyParallel: false,
  workers: 1,
  reporter: process.env.CI ? [['github'], ['list']] : [['list']],
  use: {
    baseURL: `http://localhost:${PORT}`,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    // The same promises on `<audio>`, which Safari, iPhones and iPads play through and the engine falls back to.
    {
      name: 'audio-element',
      testMatch: /(player|gig-preview|prefetch|remember|token-expiry)\.spec\.ts/,
      use: {
        ...devices['Desktop Chrome'],
        storageState: {
          cookies: [],
          origins: [{ origin: `http://localhost:${PORT}`, localStorage: [{ name: 'player:engine', value: 'off' }] }],
        },
      },
    },
  ],
  webServer: {
    command: server.command,
    url: `http://localhost:${PORT}`,
    // Playwright owns the whole lifecycle: reusing a server it did not start
    // made runs depend on who started it and when.
    reuseExistingServer: false,
    // A cold dx release build takes minutes.
    timeout: 900_000,
    env: server.env,
  },
});
