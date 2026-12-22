import { test, expect, type Page } from '@playwright/test';
import { mockDrive, seedToken } from './drive-mock';

/**
 * Tempo, key lock and EQ over the DJ engine (ADR 20261220-83 §4). The output is
 * tapped with an AnalyserNode, so the specs hear what the controls do: the
 * fixture tracks are a steady 440 Hz tone, in the EQ's mid band.
 */

const PSYTECH = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a';
const playButtons = (page: Page) => page.locator('#playlist-table tbody .play-button');
const toggle = (page: Page) => page.getByRole('button', { name: 'EQ · Tempo' });
const slider = (page: Page, name: string) => page.getByRole('slider', { name, exact: true });

async function start(page: Page, engine: 'on' | 'off') {
  await mockDrive(page, { wavSeconds: 60 });
  await seedToken(page);
  await page.addInitScript((e) => {
    localStorage.setItem('player:engine', e);
    const connect = AudioNode.prototype.connect as any;
    AudioNode.prototype.connect = function (this: AudioNode, to: any, ...rest: any[]) {
      if (to instanceof AudioDestinationNode) {
        const tap = new AnalyserNode(this.context, { fftSize: 16384, smoothingTimeConstant: 0 });
        (window as any).__tap = tap;
        connect.call(this, tap);
      }
      return connect.call(this, to, ...rest);
    } as any;
  }, engine);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect(page.locator('.player-toggle.playing')).toBeVisible();
  if (engine === 'on') {
    // The button says playing from the click on; the engine a moment later.
    await page.waitForFunction(async () => (await import('/player.js')).engineState().current?.position > 0);
  }
}

/** The output's level (RMS) and its loudest frequency in Hz. */
const heard = (page: Page) =>
  page.evaluate(() => {
    const tap = (window as any).__tap as AnalyserNode;
    const wave = new Float32Array(tap.fftSize);
    tap.getFloatTimeDomainData(wave);
    const bins = new Float32Array(tap.frequencyBinCount);
    tap.getFloatFrequencyData(bins);
    const top = bins.indexOf(Math.max(...bins));
    return {
      level: Math.sqrt(wave.reduce((sum, x) => sum + x * x, 0) / wave.length),
      hz: (top * tap.context.sampleRate) / tap.fftSize,
    };
  });

/** Track seconds played per second of output. */
async function speed(page: Page) {
  const at = () =>
    page.evaluate(async () => {
      const s = (await import('/player.js')).engineState();
      return { clock: s.clock / s.sampleRate, position: s.current.position };
    });
  const a = await at();
  await page.waitForTimeout(1_500);
  const b = await at();
  return (b.position - a.position) / (b.clock - a.clock);
}

test('tempo changes the speed, and the pitch only with key lock off', async ({ page }) => {
  await start(page, 'on');
  await toggle(page).click();
  await expect.poll(async () => (await heard(page)).hz).toBeCloseTo(440, -1);
  expect(await speed(page)).toBeCloseTo(1, 2);

  await slider(page, 'Tempo').fill('80');
  await expect(page.locator('.mixer-row', { hasText: 'Tempo' }).locator('output')).toHaveText('+8.0 %');
  await expect(toggle(page)).toHaveClass(/changed/);
  await page.waitForTimeout(600);
  expect(await speed(page)).toBeCloseTo(1.08, 2);
  expect((await heard(page)).hz).toBeCloseTo(440, -1);

  await page.locator('[data-key-lock]').uncheck();
  await expect.poll(async () => (await heard(page)).hz).toBeGreaterThan(468); // 440 × 1.08 = 475
  await page.getByRole('button', { name: 'Reset' }).click();
  await expect.poll(async () => (await heard(page)).hz).toBeLessThan(446);
  await expect(toggle(page)).not.toHaveClass(/changed/);
});

test('the EQ kills a band, and the next track keeps the setting', async ({ page }) => {
  await start(page, 'on');
  await toggle(page).click();
  await expect.poll(async () => (await heard(page)).level).toBeGreaterThan(0.1);
  const open = (await heard(page)).level;

  await slider(page, 'Low').fill('-24');
  await page.waitForTimeout(500);
  expect((await heard(page)).level).toBeGreaterThan(open * 0.7); // 440 Hz is not in the low band
  await slider(page, 'Mid').fill('-24');
  await expect(page.locator('.mixer-row', { hasText: 'Mid' }).locator('output')).toHaveText('Kill');
  await expect.poll(async () => (await heard(page)).level).toBeLessThan(open / 4);

  const first = await page.locator('.player-title').textContent();
  await page.getByRole('button', { name: 'Next track' }).click();
  await expect(page.locator('.player-title')).not.toHaveText(first!);
  await expect(page.locator('.player-toggle.playing')).toBeVisible();
  await page.waitForTimeout(1_000);
  expect((await heard(page)).level).toBeLessThan(open / 4);
  await expect(slider(page, 'Mid')).toHaveValue('-24');

  await slider(page, 'Mid').press('Escape');
  await expect(slider(page, 'Mid')).toHaveCount(0);
  await expect(toggle(page)).toHaveClass(/changed/);
});

test('the BPM follows the tempo while paused too', async ({ page }) => {
  await start(page, 'on');
  await toggle(page).click();
  await expect(page.locator('[data-mixer-bpm]')).toHaveText('128.0 BPM');
  await page.locator('.player-toggle.playing').click();
  await expect(page.locator('.player-toggle.playing')).toHaveCount(0);
  await page.waitForTimeout(500); // the last ticks
  await slider(page, 'Tempo').fill('25');
  await expect(page.locator('[data-mixer-bpm]')).toHaveText('131.2 BPM');
});

test('without the engine there are no tempo and EQ controls', async ({ page }) => {
  await start(page, 'off');
  await expect(page.locator('[data-continuous-play]')).toBeVisible();
  await expect(toggle(page)).toHaveCount(0);
});
