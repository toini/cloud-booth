import type { Page } from '@playwright/test';
import { expect, expectAudible, test } from './fixtures';

/** The search page in the app (tests/e2e/search.spec.ts has the page itself): real keys, real sound. */

const input = (page: Page) => page.locator('.search-input');
const track = (page: Page, title: string) => page.locator('.search-track', { hasText: title }).first();
const focusIsIn = (page: Page, selector: string) =>
  page.evaluate((s) => !!document.activeElement?.closest(s), selector);

test('typing finds a track, and it plays', async ({ app, device }) => {
  await app.locator('.search-link').click();
  await expect(input(app)).toBeFocused();
  // As the keyboard sends it, one key after another: none may be lost or undone.
  await device.shell('input text "drift%salpha"');
  await expect(input(app)).toHaveValue('drift alpha');
  await expect(app.locator('.search-track')).toHaveCount(2);

  await track(app, 'Alpha Drift').locator('.play-button').click();
  await expect(app.locator('.player-title')).toContainText('Alpha Drift');
  await expectAudible(device);
  expect((await device.session())?.title).toBe('Alpha Drift');
});

test('a found playlist opens, and Back returns to the results', async ({ app, device }) => {
  await app.locator('.search-link').click();
  await input(app).fill('psytech 2024');
  await app.locator('.search-playlist-link').first().click();
  await expect(app.locator('h1.playlist-title')).toHaveText('Psytech 2024');
  await expect(app.locator('#playlist-table tbody tr')).toHaveCount(4);

  await device.shell('input keyevent BACK');
  await expect(input(app)).toHaveValue('psytech 2024');
  await expect(app.locator('.search-playlist').first()).toContainText('Psytech 2024');
});

test('signing out forgets the search', async ({ app }) => {
  await app.locator('.search-link').click();
  await input(app).fill('alpha');
  await expect(app.locator('.search-track')).toHaveCount(2);
  await app.getByRole('button', { name: 'Sign out' }).click();
  await expect(app.locator('.login-card')).toBeVisible();
  await expect(app.locator('body')).not.toContainText('Alpha Drift');
});

test('on a TV the remote reaches the search, its results, and the header again', async ({ app, device }) => {
  test.skip(!(await device.isTv()), 'Needs a TV');
  const press = async (key: string, until: string, most = 12) => {
    const trail: string[] = [];
    for (let i = 0; i < most && !(await focusIsIn(app, until)); i++) {
      await device.shell(`input keyevent DPAD_${key}`);
      await app.waitForTimeout(200);
      trail.push(await app.evaluate(() => document.activeElement?.className || document.activeElement?.tagName || ''));
    }
    expect(await focusIsIn(app, until), `${key} reaches ${until}, by way of ${trail.join(' > ')}`).toBe(true);
  };

  // The box opens the TV's keyboard, which has the arrows until Back closes it.
  const keyboard = async () => /mInputShown=true/.test(await device.shell('dumpsys input_method'));
  const closeKeyboard = async () => {
    await expect.poll(keyboard).toBe(true);
    await device.shell('input keyevent BACK');
    await expect.poll(keyboard).toBe(false);
    await expect(input(app)).toBeFocused();
  };

  await app.locator('.sidebar-toggle').focus();
  await press('RIGHT', '.search-link');
  await device.shell('input keyevent DPAD_CENTER');
  await expect(input(app)).toBeFocused();
  await device.shell('input text "alpha"');
  await expect(app.locator('.search-track .play-button:not([disabled])')).toHaveCount(2);
  await closeKeyboard();

  await press('DOWN', '.search-track');
  await device.shell('input keyevent DPAD_CENTER');
  await expect(app.locator('.player-title')).toContainText('Alpha Drift');
  await expectAudible(device);

  await press('UP', '.search-input');
  // With the keyboard up and music on, the box is still in sight.
  await expect.poll(keyboard).toBe(true);
  await expect.poll(() => input(app).evaluate((el) => {
    const r = el.getBoundingClientRect();
    return r.bottom <= innerHeight && document.elementFromPoint(r.left + r.width / 2, r.bottom - 4) === el;
  })).toBe(true);
  await closeKeyboard();
  await press('UP', '.top-row');
});
