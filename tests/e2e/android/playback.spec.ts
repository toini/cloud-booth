import { APP } from './device';
import { drive, expect, expectAudible, expectPosition, expectSilent, openPlaylist, play, row, seekTo, test } from './fixtures';

/** The player on Android: the page's controls against the media service that really plays. */

test('a press on the waveform seeks, and it plays on from there', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  // Three minutes long.
  await seekTo(app, 0.5);
  await expectPosition(device, 85, 100);
  await expectAudible(device);
});

test('next and previous step through the playlist', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One');
  await expectAudible(device);
  await app.getByRole('button', { name: 'Next track' }).click();
  await expect(app.locator('.player-title')).toContainText('Gig Two');
  await expect.poll(async () => (await device.session())?.title).toBe('Gig Two');
  await expectAudible(device);
  await app.getByRole('button', { name: 'Previous track' }).click();
  await expect.poll(async () => (await device.session())?.title).toBe('Gig One');
  await expectAudible(device);
});

test('Next on a headset or the lock screen goes to the next track, without Continuous', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  for (const title of ['Beta Pulse', 'Gamma Echo']) {
    await device.mediaKey('next');
    await expect.poll(async () => (await device.session())?.title).toBe(title);
    await expect(app.locator('.player-title')).toContainText(title);
  }
  await expectAudible(device);
});

test('without Continuous the music stops at the end of the track', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  await seekTo(app, 0.98);
  await expectSilent(device);
  expect((await device.session())?.title).toBe('Alpha Drift');
});

test('a pause right after a jump keeps the place for the next start', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  // The file's own length, not the one Traktor has: the press is a fraction of it.
  await expect(app.locator('.player-time')).toContainText('/3:00');
  await seekTo(app, 0.5);
  await expectPosition(device, 85, 100);
  await app.locator('.player-toggle').click();
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await device.detach();
  await device.shell(`am force-stop ${APP}`);
  const page = await device.launch();
  await expect(page.locator('.player-title')).toContainText('Alpha Drift');
  await expect(page.locator('.player-time')).toContainText(/1:[2-4]\d\//);
});

test('Continuous plays the next row when a track ends, also with the screen off', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One');
  await app.locator('[data-continuous-play]').check();
  await expectAudible(device);
  await seekTo(app, 0.95);
  await device.shell('input keyevent KEYCODE_SLEEP');
  try {
    await expect.poll(async () => (await device.session())?.title, { timeout: 40_000 }).toBe('Gig Two');
    await expectAudible(device);
  } finally {
    await device.shell('input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard');
  }
  await expect(app.locator('.player-title')).toContainText('Gig Two');
});

test('Preview set starts each track at its load cue', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await app.locator('[data-preview-set]').click();
  await expect(app.locator('[data-preview-chip]')).toBeVisible();
  await expectAudible(device);
  // Gas Chamber's load cue is at two minutes.
  await row(app, 'Gas Chamber').locator('.play-button').click();
  await expect.poll(async () => (await device.session())?.title).toBe('Gas Chamber');
  await expectPosition(device, 120, 135);
  await expect(app.locator('[data-preview-chip]')).toBeVisible();
  await expectAudible(device);
});

test('MP3 and FLAC files play', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One'); // .mp3
  await expectAudible(device);
  await play(app, 'Gig Two'); // .flac
  await expect.poll(async () => (await device.session())?.title).toBe('Gig Two');
  await expectAudible(device);
});

test('a WAV gets its waveform, drawn from a few reads', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expect(app.locator('.waveform')).not.toContainText('Markers only');
  await expect.poll(() => app.locator('.waveform-canvas svg').evaluate((e) => e.innerHTML.length)).toBeGreaterThan(1000);
  await expectAudible(device);
});

test('an MP3 gets its waveform', async ({ app }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One');
  await expect(app.locator('.waveform')).not.toContainText('Markers only');
  await expect.poll(() => app.locator('.waveform-canvas svg').evaluate((e) => e.innerHTML.length)).toBeGreaterThan(1000);
});

test('jumping an hour ahead in a two-hour MP3 does not download what it skips', async ({ app, device }) => {
  await openPlaylist(app, 'Recorded sets');
  await play(app, 'Z11-3 2021-09-17');
  await expectAudible(device);
  await drive.reset();
  await seekTo(app, 0.5);
  await expectPosition(device, 3400, 3800);
  await expectAudible(device);
  // Half of the file is 29 MB; a minute of audio around the new place is 0.5 MB.
  expect(await drive.bytesOf('drive-z11-3')).toBeLessThan(10_000_000);
});

test('the waveform shows Traktor\'s cues and loops, and what a preview plays', async ({ app }) => {
  // Drawn in Rust (waveform_native.rs), so the shapes are known by their colours.
  const drawn = (fill: string) => app.locator(`.waveform-canvas rect[fill="${fill}"]`);
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One');
  await expect(drawn('rgba(76,175,80,0.3)'), 'loops').toHaveCount(2);
  await expect(drawn('#4caf50'), 'cues').toHaveCount(1);
  await expect(drawn('#ffb300'), 'load cues').toHaveCount(1);
  await expect(drawn('rgba(255,255,255,0.08)'), 'the preview range').toHaveCount(0);

  await app.locator('[data-preview-set]').click();
  await row(app, 'Gas Chamber').locator('.play-button').click();
  await expect(app.locator('[data-preview-range]')).toHaveAttribute('data-start', '120');
  await expect(drawn('rgba(255,255,255,0.08)'), 'the preview range').toHaveCount(1);
});
