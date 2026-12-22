import { defineConfig, devices } from '@playwright/test';

// Remote control (ADR 20261018-63) needs the hub with fake users, so these specs
// get a server of their own. Drive is still mocked per page.
//
// The server cannot reach Google from a test, so RemoteAuth:FakeUsers maps the
// fixture tokens to users. The server refuses to start with it outside
// Development.
export const PORT = Number(process.env.REMOTE_E2E_PORT ?? 5361);

const env = {
  ASPNETCORE_ENVIRONMENT: 'Development',
  RemoteAuth__FakeUsers: 'fixture-access-token=toni;other-user-token=mallory',
};


const server = {
  command: 'cd ../.. && crates/app/build-web.sh && cargo run --release -p server',
  env: { ...env, PORT: String(PORT), STATIC_DIR: 'target/dx/app/release/web/public' },
};

export default defineConfig({
  testDir: '.',
  testMatch: /remote.*\.spec\.ts/,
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
  webServer: {
    command: server.command,
    url: `http://localhost:${PORT}`,
    reuseExistingServer: false,
    // A cold dx release build takes minutes.
    timeout: 900_000,
    env: server.env,
  },
});
