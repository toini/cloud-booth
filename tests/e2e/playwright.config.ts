import { defineConfig, devices } from '@playwright/test';

// A port of its own. 5048 is the launchSettings default, so a hand-started dev
// server or a second agent running this same suite would fight over it — which
// produced servers dying mid-run and a different set of failures every time.
const PORT = 5049;

// E2E_SERVER=rust runs the suite against the Rust port (ADR 20261220-17): the
// Dioxus build of crates/app, served by crates/server. dotnet stays the default.
const RUST = process.env.E2E_SERVER === 'rust';

const dotnetServer = {
  command:
    'dotnet run --project ../../TraktorGoogleDrive/TraktorGoogleDrive.csproj '
    + `--urls http://localhost:${PORT}`,
  env: {
    GITHUB_USERNAME: process.env.GITHUB_USERNAME ?? 'toini',
    GITHUB_TOKEN: process.env.GITHUB_TOKEN ?? '',
  },
};

const rustServer = {
  command:
    'cd ../.. && dx build --package app --platform web --release '
    + '&& cargo run --release -p server',
  // dx's web output; relative to the repository root, where the server runs.
  env: { PORT: String(PORT), STATIC_DIR: 'target/dx/app/release/web/public' },
};

export default defineConfig({
  testDir: '.',
  // Remote control and the code flow run against the ASP.NET host:
  // playwright.remote.config.ts and playwright.auth.config.ts.
  testIgnore: /(remote.*|auth-session)\.spec\.ts/,
  // Blazor WASM boot is ~3-8s cold; the default 5s expect timeout is too tight.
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
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
  webServer: {
    command: (RUST ? rustServer : dotnetServer).command,
    url: `http://localhost:${PORT}`,
    // Playwright owns the whole lifecycle: reusing a server it did not start
    // made runs depend on who started it and when.
    reuseExistingServer: false,
    // A cold dx release build takes minutes.
    timeout: RUST ? 900_000 : 240_000,
    env: (RUST ? rustServer : dotnetServer).env,
  },
});
