import { test as base } from '@playwright/test';
import { Car } from './car';
import { approvePairing, expect, expectAudible, expectSilent, SIGN_IN, withDevice } from './fixtures';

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
