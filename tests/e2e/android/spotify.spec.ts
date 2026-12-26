import { request, type Page } from '@playwright/test';
import { APP, type Device } from './device';
import { expect, SIGN_IN, test } from './fixtures';

/** Spotify in the app (ADR 20261222-46): signing in goes through a browser, everything else stays in the app. */

const nav = (page: Page) => page.locator('[data-spotify-nav]');
const rows = (page: Page) => page.locator('[data-spotify-row]');

async function open(page: Page, name: string): Promise<void> {
  // A page still starting has no toggle yet, which would look like a docked sidebar.
  await expect(nav(page).locator('a').first()).toBeAttached();
  const toggle = page.locator('.sidebar-toggle');
  if (await toggle.isVisible()) await toggle.click();
  await nav(page).getByRole('link', { name }).click();
}

/** The system browser took over; back to the app, which kept running. */
async function returnFromBrowser(device: Device): Promise<void> {
  await expect.poll(() => device.inFront(), 'a browser opened').toBe(false);
  // On a fresh emulator Chrome opens its first-run screen a moment later, over an app that came back too soon.
  await expect(async () => {
    if (!(await device.inFront())) await device.launch();
    await new Promise((r) => setTimeout(r, 1000));
    expect(await device.inFront(), 'the app stays in front').toBe(true);
  }).toPass({ timeout: 60_000 });
}

test('connects through a browser, lists, survives a restart, stores nothing, disconnects', async ({ app, device }) => {
  test.skip(await device.isTv(), 'Spotify is not offered on a TV');
  await open(app, 'Connect Spotify');
  await app.getByRole('button', { name: 'Accept and connect' }).click();
  const code = (await app.locator('[data-spotify-code]').textContent())!;
  expect(code).toMatch(/^\d{3} \d{3}$/);
  const out = app.getByRole('link', { name: 'Continue to Spotify' });
  const spotify = (await out.getAttribute('href'))!;
  await out.click();
  await returnFromBrowser(device);

  // What the person does in that browser, which shares no cookie with the app: agree, compare the number, confirm.
  const origin = `http://localhost:${process.env.ANDROID_E2E_SERVER_PORT}`;
  const browser = await request.newContext({ extraHTTPHeaders: { Origin: origin } });
  const consent = await (await browser.get(spotify)).text();
  const callback = /href="([^"]+code=[^"]+)">Agree/.exec(consent)![1].replaceAll('&amp;', '&');
  const confirm = await (await browser.get(callback)).text();
  expect(confirm).toContain(code);
  const state = new URL(callback).searchParams.get('state')!;
  const done = await browser.post(`${origin}/api/spotify/approve`, { form: { state } });
  expect(await done.text()).toContain('Spotify is connected');
  await browser.dispose();

  let page = await device.attach();
  await expect(page.getByRole('heading', { name: 'Spotify is connected' })).toBeVisible();
  await open(page, 'Fake warm-up');
  await expect(rows(page)).toHaveCount(6);
  await rows(page).first().getByRole('link', { name: /Play .* on Spotify/ }).click();
  await returnFromBrowser(device);

  await device.shell(`am force-stop ${APP}`);
  page = await device.launch(SIGN_IN);
  await open(page, 'Liked tracks');
  await expect(rows(page)).toHaveCount(3);
  const kept = await device.shell(`run-as ${APP} grep -rlE 'warmup1|Fake warm-up|Made-up song' . || true`);
  expect(kept.trim(), 'files holding what Spotify sent').toBe('');

  await open(page, 'Spotify connection');
  await page.getByRole('button', { name: 'Disconnect Spotify' }).click();
  await expect(page.getByRole('heading', { name: 'Connect Spotify' })).toBeVisible();
});

test('connected in a browser, the app has it without a Spotify sign-in; disconnected there, the app loses it', async ({ app, device }) => {
  test.skip(await device.isTv(), 'Spotify is not offered on a TV');
  await expect(nav(app).getByRole('link')).toHaveText(['Connect Spotify']);
  const origin = `http://localhost:${process.env.ANDROID_E2E_SERVER_PORT}`;
  const browser = await request.newContext({
    baseURL: origin, extraHTTPHeaders: { Origin: origin, Authorization: `Bearer ${SIGN_IN.token}` },
  });
  const { authorize_url: spotify } = await (await browser.post('/api/spotify/connect')).json();
  // The cookie that says "the same browser" is Secure, which this client sends over https only: so it confirms.
  const consent = await (await browser.get(spotify)).text();
  const callback = /href="([^"]+code=[^"]+)">Agree/.exec(consent)![1].replaceAll('&amp;', '&');
  await browser.get(callback);
  const state = new URL(callback).searchParams.get('state')!;
  await browser.post('/api/spotify/approve', { form: { state } });
  expect((await (await browser.get('/api/spotify/status')).json()).connected).toBe(true);

  await device.shell(`am force-stop ${APP}`);
  const page = await device.launch(SIGN_IN);
  await open(page, 'Fake warm-up');
  await expect(rows(page)).toHaveCount(6);

  expect((await browser.post('/api/spotify/disconnect')).status()).toBe(204);
  await browser.dispose();
  await open(page, 'Liked tracks');
  await expect(page.getByRole('heading', { name: 'Connect Spotify' })).toBeVisible();
  await expect(nav(page).getByRole('link')).toHaveText(['Connect Spotify']);
});

test('a TV shows nothing of Spotify', async ({ app, device }) => {
  test.skip(!(await device.isTv()), 'Only a TV leaves it out');
  await expect(app.locator('.folder-tree .tree-label').first()).toBeAttached();
  await new Promise((r) => setTimeout(r, 3000)); // it would come after the server's answer
  await expect(nav(app)).toHaveCount(0);
});
