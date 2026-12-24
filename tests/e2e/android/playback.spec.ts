import { APP } from './device';
import { drive, expect, expectAudible, expectMix, expectPosition, expectSilent, openPlaylist, play, row, seekTo, test } from './fixtures';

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

test('Next pressed twice quickly on a headset goes two tracks ahead', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectPosition(device, 2, 60);
  await device.shell('cmd media_session dispatch next; cmd media_session dispatch next');
  await expect.poll(async () => (await device.session())?.title).toBe('Gamma Echo');
  await expect(app.locator('.player-title')).toContainText('Gamma Echo');
  await expectAudible(device);
});

test('a track reached with Next outside the app comes back under its own name', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  // By then the page has told the service which track comes next.
  await expectPosition(device, 2, 60);
  await device.mediaKey('next');
  await expect(app.locator('.player-title')).toContainText('Beta Pulse');
  await expectPosition(device, 2, 60);
  await app.locator('.player-toggle').click();
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await device.detach();
  await device.shell(`am force-stop ${APP}`);
  const page = await device.launch();
  await expect(page.locator('.player-title')).toContainText('Beta Pulse');
  // The artist too, before its playlist is open again.
  await page.locator('.player-toggle').click();
  await expect.poll(async () => {
    const session = await device.session();
    return [session?.state, session?.title, session?.artist];
  }).toEqual(['PLAYING', 'Beta Pulse', 'Test Artist Two']);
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

test('with Continuous on, the next track follows without a break in the sound', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig Four');
  await app.locator('[data-continuous-play]').check();
  await expectAudible(device);
  await play(app, 'Gig Two'); // 40 seconds long
  await expect.poll(async () => (await device.session())?.title).toBe('Gig Two');
  await expect.poll(async () => (await device.session())?.title, { timeout: 60_000 }).toBe('Gig Three');
  await new Promise((r) => setTimeout(r, 2500));
  expect(await device.breaks()).toEqual([]);
  // Nor does it start over: the page follows the player, and must not take that for a second press on the row.
  const log = await device.shell('logcat -d -v brief -s EnginePlayer:I');
  expect(log.slice(log.lastIndexOf('started '))).not.toContain('seek to');
});

test('a preview set mixes two tracks with a beatgrid on the beat, and the second one plays on', async ({ app, device }) => {
  await openPlaylist(app, 'Beat Mix');
  await app.locator('[data-preview-set]').click();
  await expectMix(device, 'Mix One', 'Mix Two', 7.6);
});

test('a preview set mixes out of a track brought back after a restart', async ({ app, device }) => {
  await openPlaylist(app, 'Beat Mix');
  await play(app, 'Mix One');
  await expectAudible(device);
  await app.locator('.player-toggle').click();
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await device.detach();
  await device.shell(`am force-stop ${APP}`);
  const page = await device.launch();
  await expect(page.locator('.player-title')).toContainText('Mix One');
  await openPlaylist(page, 'Beat Mix');
  await page.locator('[data-preview-set]').click();
  await expect.poll(() => device.shell('logcat -d -s EnginePlayer'), { timeout: 30_000 }).toMatch(/queued \d+: BEAT_MATCHED(?![\s\S]*queued)/);
  await expectAudible(device);
});

test('with Continuous on, the same two tracks follow each other without a mix', async ({ app, device }) => {
  await openPlaylist(app, 'Beat Mix');
  await play(app, 'Mix One');
  await app.locator('[data-continuous-play]').check();
  const title = async () => (await device.session())?.title;
  await expect.poll(title).toBe('Mix One');
  await expect.poll(title, { timeout: 80_000, intervals: [300] }).toBe('Mix Two');
  // The whole of the first track, 40 seconds: a mix would begin at 32.
  expect((await device.output())?.frames ?? 0, 'frames played').toBeGreaterThan(39 * 48_000);
  await expectAudible(device);
});

test('a preview set with a track that has no beatgrid follows without a break', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig Two'); // 40 seconds long
  await expectAudible(device);
  await app.locator('[data-preview-set]').click();
  await expect.poll(async () => (await device.session())?.title, { timeout: 80_000 }).toBe('Gig Three');
  await new Promise((r) => setTimeout(r, 2500));
  expect(await device.breaks()).toEqual([]);
  expect(await device.shell('logcat -d -s EnginePlayer')).not.toMatch(/(CROSSFADE|BEAT_MATCHED) from/);
});

test('a track that cannot play says so in a plain sentence', async ({ app }) => {
  await openPlaylist(app, 'Psytech 2024');
  await drive.fail(500);
  await row(app, 'Gamma Echo').locator('.play-button').click();
  const banner = app.locator('.error-banner', { hasText: 'Playback failed' });
  await expect(banner).toBeVisible({ timeout: 40_000 });
  await banner.getByRole('button', { name: /show details/i }).click();
  const detail = app.locator('.error-detail', { hasText: 'fileId' });
  await expect(detail).toContainText('This track can’t be played');
  await expect(detail).not.toContainText(/Exception|ERROR_CODE|detail=|dev\.tgd/);
});

test('without a connection, a track says that the connection is missing', async ({ app, device }) => {
  test.skip(await device.isTv(), 'The TV emulator is on Ethernet, which airplane mode leaves on');
  await openPlaylist(app, 'Psytech 2024');
  try {
    await device.shell('cmd connectivity airplane-mode enable');
    await expect.poll(() => device.online(), 'the network is gone').toBe(false);
    await row(app, 'Gamma Echo').locator('.play-button').click();
    const banner = app.locator('.error-banner', { hasText: 'Playback failed' });
    await expect(banner).toBeVisible({ timeout: 40_000 });
    await banner.getByRole('button', { name: /show details/i }).click();
    await expect(app.locator('.error-detail', { hasText: 'fileId' })).toContainText('Can’t reach Cloud Booth');
  } finally {
    await device.shell('cmd connectivity airplane-mode disable');
  }
  await expect.poll(() => device.online(), { timeout: 30_000 }).toBe(true);
});
