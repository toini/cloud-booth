import { test as base } from '@playwright/test';
import { Car } from './car';
import { approvePairing, expect, expectAudible, expectSilent, google, SIGN_IN, withDevice } from './fixtures';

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
  await car.tap('Search');
  await car.shell('input text "gas%schamber"');
  await car.tap('Gas Chamber');
  await expectAudible(car);
  expect(await title(car)).toBe('Gas Chamber');
});

test('signed out, the car asks to sign in; an approved code opens the library', async ({ car }) => {
  await car.openMedia();
  await car.find('Sign in');
  await car.openSignIn({ server: SIGN_IN.server, drive: SIGN_IN.drive }, true);
  let code: string | undefined;
  await expect.poll(async () => {
    code = (await car.screen()).map((n) => n.text).find((t) => /^[A-Z2-9]{4}-[A-Z2-9]{4}$/.test(t));
    return code;
  }).toBeTruthy();
  await approvePairing(code!);
  await car.openMedia();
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

test('the next track follows when one ends', async ({ library: car }) => {
  await car.tap('Playlists');
  await car.tap('Gig Prep');
  await car.tap('Gig Two'); // 40 seconds long
  await expect.poll(() => title(car)).toBe('Gig Two');
  await expect.poll(() => title(car), { timeout: 60_000 }).toBe('Gig Three');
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
