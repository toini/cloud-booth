import { test as base } from '@playwright/test';
import { Car, CAR_APP } from './car';
import { approvePairing, drive, expect, expectAudible, expectPosition, expectSilent, google, SIGN_IN, withDevice } from './fixtures';

/** The car: browsing, playing, searching and signing in through the car's own media app (docs/specs/ux-devices.md). */

const test = base.extend<{ car: Car; library: Car }>({
  car: async ({}, use, info) => withDevice(new Car(process.env.ANDROID_SERIAL ?? ''), use, info),
  /** Signed in, with our library on the car's screen. */
  library: async ({ car }, use) => {
    await car.openSignIn(SIGN_IN);
    await car.openMedia();
    await car.find('Z11-3 2021-09-17');
    await use(car);
  },
});

const title = async (car: Car) => (await car.session())?.title;
const sleep = (seconds: number) => new Promise((r) => setTimeout(r, seconds * 1000));

/** Signs in as people do: the car shows a code, a signed-in browser approves it. */
async function pair(car: Car): Promise<void> {
  await car.openSignIn({ server: SIGN_IN.server, drive: SIGN_IN.drive }, true);
  let code: string | undefined;
  await expect.poll(async () => {
    code = (await car.screen()).map((n) => n.text).find((t) => /^[A-Z2-9]{4}-[A-Z2-9]{4}$/.test(t));
    return code;
  }).toBeTruthy();
  await approvePairing(code!);
  await car.openMedia();
}

test('a playlist opens from the browse tree, and its track plays', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig One');
  await expectAudible(car);
  expect(await title(car)).toBe('Gig One');
});

test('the controls on the car\'s screen pause, play and step', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig One');
  await expectAudible(car);
  await car.press('play_pause_stop');
  await expectSilent(car);
  await car.press('play_pause_stop');
  await expectAudible(car);
  await car.press('skip_next');
  await expect.poll(() => title(car)).toBe('Gig Two');
  await expectAudible(car);
});

test('a recorded set plays from Sets, and is then in Recent', async ({ library: car }) => {
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
  await car.press('play_pause_stop'); // the screen can be read once it is still
  await expectSilent(car);
  await car.shell('input keyevent BACK'); // from the player to the library
  await car.tap('Recent');
  await car.find('Z11-3 2021-09-17');
});

test('search finds a track, and it plays', async ({ library: car }) => {
  await car.search('gas chamber');
  await car.tap('Gas Chamber');
  await expectAudible(car);
  expect(await title(car)).toBe('Gas Chamber');
});

test('search finds a playlist by its name, and it opens', async ({ library: car }) => {
  await car.search('night gig'); // any order, as in the search box
  await car.find('6 tracks'); // as the browse tree counts them
  await car.tap('Gig Night');
  await car.tap('Gig One');
  await expectAudible(car);
  expect(await title(car)).toBe('Gig One');
});

test('among 6,000 more tracks, search finds one by its metadata that is in no playlist, and it plays', async ({ car }) => {
  await drive.largeCollection();
  await car.openSignIn(SIGN_IN);
  await car.openMedia();
  await car.search('label:salt hollow engine 411');
  await car.tap('Hollow Engine 411');
  await expectAudible(car);
  expect(await title(car)).toBe('Hollow Engine 411');

  const loaded = await car.shell('logcat -d -s TgdLibrary');
  // After a restart the first search reads the copy the car kept: Drive does not answer.
  await drive.fail(500);
  await car.shell(`am force-stop --user current ${CAR_APP}; am force-stop --user current com.android.car.media; logcat -c`);
  await car.openMedia();
  await car.search('label:salt hollow engine 911');
  await car.find('Hollow Engine 911');
  const log = await car.shell('logcat -d -s TgdLibrary');
  console.log(/library: .*/.exec(loaded)?.[0]);
  const ready = Number(/search: ready in (\d+) ms/.exec(log)?.[1]);
  const slowest = Math.max(...[...log.matchAll(/search: (\d+) us/g)].map((m) => Number(m[1]) / 1000));
  console.log(`the first search was ready after ${ready} ms, and the slowest took ${slowest.toFixed(1)} ms`);
  expect(ready).toBeLessThan(2000);
  expect(slowest).toBeLessThan(200);
});

test('a voice request plays a playlist or a track; one that finds nothing leaves the music alone', async ({ library: car }) => {
  await car.say('play my gig night playlist');
  await expect.poll(() => title(car)).toBe('Gig One');
  await expectAudible(car);
  await car.press('skip_next');
  await expect.poll(() => title(car), 'the playlist is the queue').toBe('Gig Two');
  await car.say('play the gas chamber');
  await expect.poll(() => title(car)).toBe('Gas Chamber');
  // The names the assistant took apart come before the phrase.
  await car.say('gas chamber', { 'android.intent.extra.title': 'gig three' });
  await expect.poll(() => title(car)).toBe('Gig Three');
  await car.say('play the gas chamber');
  await expect.poll(() => title(car)).toBe('Gas Chamber');
  await car.say('zzzzzzzz');
  await sleep(3);
  expect(await title(car)).toBe('Gas Chamber');
  await expectAudible(car);
});

test('signed out, the car asks to sign in; an approved code opens the library', async ({ car }) => {
  await car.openMedia();
  await car.find('Sign in');
  await pair(car);
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
});

test('signing out stops the music', async ({ library: car }) => {
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
  await car.openSignIn();
  await car.tap('Sign out');
  await car.find('Not signed in.');
  await expectSilent(car);
});

test('started again after playing, the car shows no empty player bar', async ({ library: car }) => {
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
  await car.shell(`am force-stop --user current com.android.car.media; am force-stop --user current ${CAR_APP}`);
  await car.openMedia();
  await car.find('Playlists');
  await sleep(5); // the car prepares the session some seconds after it has connected
  expect((await car.screen()).filter((n) => n.id === 'minimized_playback_controls')).toEqual([]);
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
});

test('signed out after playing, the car shows no empty player bar', async ({ library: car }) => {
  await car.tap('Z11-3 2021-09-17');
  await expectAudible(car);
  await car.openSignIn();
  await car.tap('Sign out');
  await car.find('Not signed in.');
  await car.openMedia();
  await car.find('Sign in');
  // Android 13's car hides the bar behind the prompt, 14's does not: what the system was told is the same on both.
  expect(await car.hasMetadata(), 'the session still describes a track').toBe(false);
  expect((await car.screen()).filter((n) => n.id === 'minimized_playback_controls' || n.text === 'No Title')).toEqual([]);
});

test('with another app in front the music plays on, and the steering wheel\'s keys pause, play and step', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig One');
  await expectAudible(car);
  await car.shell('input keyevent KEYCODE_HOME');
  await expectAudible(car);
  await car.mediaKey('pause');
  await expectSilent(car);
  await car.mediaKey('play');
  await expectAudible(car);
  await car.mediaKey('next');
  await expect.poll(() => title(car)).toBe('Gig Two');
  await expectAudible(car);
});

test('the next track follows when one ends, queued in the engine without a gap', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig Two'); // 40 seconds long
  await expect.poll(() => title(car)).toBe('Gig Two');
  await expect.poll(() => title(car), { timeout: 60_000 }).toBe('Gig Three');
  // Android 13 keeps no fine enough record of the sound itself; the engine says what it did.
  const engine = await car.shell('logcat -d -s EnginePlayer');
  const [queued, started] = [/queued (\d+): GAPLESS/.exec(engine), [...engine.matchAll(/started (\d+)/g)].map((m) => m[1])];
  expect(started, engine).toContain(queued?.[1]);
  await expectAudible(car);
});

test('the music plays on through a network drop', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('My Sets');
  await car.tap('Psytech 2024');
  await car.tap('Alpha Drift');
  await expectAudible(car);
  await car.shell('cmd connectivity airplane-mode enable');
  await expect.poll(() => car.online(), 'the network is gone').toBe(false);
  await new Promise((r) => setTimeout(r, 15_000));
  await expectAudible(car);
  await car.shell('cmd connectivity airplane-mode disable');
  await expect.poll(() => car.online(), { timeout: 30_000 }).toBe(true);
});

test('a press on the progress bar jumps there, without downloading what it skips', async ({ library: car }) => {
  await car.tap('Z11-3 2021-09-17'); // two hours long
  await expectAudible(car);
  await car.press('playback_seek_bar');
  await expectPosition(car, 3400, 3900);
  await expectAudible(car);
  expect(await drive.bytesOf('drive-z11-3'), 'bytes read of 58 MB').toBeLessThan(15_000_000);
});

test('when the token runs out, the music goes on and the next track plays with a renewed one', async ({ car }) => {
  test.setTimeout(300_000);
  await google.tokensLive(70);
  await pair(car);
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig One');
  await expectAudible(car);
  const before = await google.refreshes();
  const old = await drive.tokenInUse();
  await google.renewWith(1 - old);
  await google.tokensLive(3600);
  await sleep(70);
  await drive.expireToken(old);
  await expectAudible(car);
  for (const next of ['Gig Two', 'Gig Three']) {
    await car.press('skip_next');
    await expect.poll(() => title(car)).toBe(next);
    await expectAudible(car);
  }
  expect(await google.refreshes(), 'renewed').toBeGreaterThan(before);
});

test('with access revoked, the car asks to sign in again', async ({ car }) => {
  test.setTimeout(300_000);
  await google.tokensLive(70);
  await pair(car);
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig One');
  await expectAudible(car);
  await google.revokeAll();
  await sleep(20); // the app has to renew by now
  await car.press('skip_next');
  await car.press('skip_next');
  await expectSilent(car);
  await car.find('Sign in');
  const shown = (await car.screen()).map((n) => n.text).join('\n');
  expect(shown).not.toMatch(/Exception|dev\.tgd|detail=/);
});

test('a Drive that does not answer gives a readable message', async ({ car }) => {
  await drive.fail(500);
  await car.openSignIn(SIGN_IN);
  await car.openMedia();
  await car.find('Cloud Booth isn’t working right now.');
});

// As on the web: only a preview set mixes, and the car has none.
test('two tracks with a beatgrid follow each other without a mix', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Beat Mix');
  await car.tap('Mix One');
  await expect.poll(() => title(car)).toBe('Mix One');
  await expect.poll(() => title(car), { timeout: 80_000, intervals: [300] }).toBe('Mix Two');
  // The whole of the first track, 40 seconds: a mix would begin at 32. Counted in sound played, not by the clock.
  expect((await car.output())?.frames ?? 0, 'frames played').toBeGreaterThan(39 * 48_000);
  await expectAudible(car);
});

test('with a large library, the first start has a playlist to play within its time budget', async ({ car }) => {
  await drive.largeLibrary();
  await car.openSignIn(SIGN_IN);
  const asked = Date.now();
  await car.openMedia();
  await car.tap('Playlists');
  await car.tap('My Sets');
  await car.tap('Psytech 2024');
  await car.find('Alpha Drift');
  const seconds = (Date.now() - asked) / 1000;
  console.log(`the playlist after ${seconds.toFixed(1)} s`);
  // The car waits for the file index: 14 s here, listed in parts; page by page it would be 49 s or more. The taps themselves take 13 s.
  expect(seconds).toBeLessThan(50);
  await car.tap('Alpha Drift');
  await expectAudible(car);
});

test('from the second start on, a large library shows at once from the copy the car kept', async ({ car }) => {
  await drive.largeLibrary();
  await car.openSignIn(SIGN_IN);
  const secondsToPlaylists = async () => {
    const asked = Date.now();
    await car.openMedia();
    await car.tap('Playlists');
    await car.find('My Sets');
    return (Date.now() - asked) / 1000;
  };
  const first = await secondsToPlaylists();
  await car.shell(`am force-stop --user current ${CAR_APP}; am force-stop --user current com.android.car.media`);
  const second = await secondsToPlaylists();
  console.log(`playlists after ${first.toFixed(1)} s, on the second start ${second.toFixed(1)} s`);
  // The first start waits for two listing pages in a row, 7 s each; the second for none. Both include the same taps.
  expect(first - second, 'seconds saved').toBeGreaterThan(8);
});
