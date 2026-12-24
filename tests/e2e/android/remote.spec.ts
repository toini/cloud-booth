import { request } from '@playwright/test';
import { expect, expectAudible, expectPosition, expectSilent, openPlaylist, play, SIGN_IN, test } from './fixtures';

/**
 * Remote control: the app joins its account's room over its own WebSocket (ADR 20261220-17, "The remote hub on Android").
 * The other device is a hand-built client speaking docs/specs/remote-protocol.md.
 */

type Frame = { type: string; id?: string; data: any };

/** Another device of the same account, in the room. `last` is the newest frame of a type. */
async function otherDevice() {
  const origin = `http://localhost:${process.env.ANDROID_E2E_SERVER_PORT}`;
  const http = await request.newContext({ extraHTTPHeaders: { Origin: origin } });
  const answer = await http.post(`${origin}/api/remote/ticket`, { headers: { Authorization: `Bearer ${SIGN_IN.token}` } });
  expect(answer.status()).toBe(200);
  const { ticket } = await answer.json();
  await http.dispose();
  const url = `${origin.replace('http', 'ws')}/api/remote/hub?access_token=${encodeURIComponent(ticket)}`;
  // Node's WebSocket takes extra request headers in its second argument.
  const ws = new WebSocket(url, { headers: { Origin: origin } } as any);
  await new Promise<void>((resolve, reject) => {
    ws.onopen = () => resolve();
    ws.onerror = () => reject(new Error('the hub refused the other device'));
  });
  const frames: Frame[] = [];
  ws.onmessage = (e) => void frames.push(JSON.parse(String(e.data)));
  const send = (type: string, data: object, id?: string) => ws.send(JSON.stringify({ type, id, data }));
  const ping = setInterval(() => send('Ping', {}), 10_000);
  const last = (type: string) => frames.filter((f) => f.type === type).at(-1)?.data;
  send('Join', { deviceId: 'other', tabId: 'other', name: 'Other device' }, 'join');
  await expect.poll(() => last('Room')).toBeTruthy();
  let commands = 0;
  return {
    last,
    names: (): string[] => last('Room').devices.map((d: { name: string }) => d.name),
    /** Sends a command to whichever device is playing, and expects that it was carried out. */
    async command(kind: string, more: object = {}) {
      const id = `command-${++commands}`;
      send('Send', { commandId: id, kind, ...more }, id);
      await expect.poll(() => frames.find((f) => f.type === 'Result' && f.id === id)?.data.ok, kind).toBe(true);
    },
    /** This device plays a track of its own, and carries out what it is told, as a laptop would. */
    async plays(title: string) {
      const snapshot = {
        v: 1, seq: 0, deviceId: 'other', deviceName: 'Other device', state: 'Playing', position: 10,
        track: { fileId: 'drive-alpha-sets', title, playlistUuid: null, isWav: true, duration: 180 },
        continuous: false, previewActive: false, preview: null, queuePosition: 1, queueCount: 3, castDeviceName: null, needsSignIn: false,
      };
      const publish = () => send('Publish', { ...snapshot, seq: ++snapshot.seq });
      const told: { kind: string; seconds?: number }[] = [];
      ws.addEventListener('message', (e) => {
        const frame: Frame = JSON.parse(String(e.data));
        if (frame.type !== 'Command') return;
        const { commandId, kind, seconds } = frame.data;
        if (kind !== 'requestSnapshot') told.push({ kind, ...(seconds == null ? {} : { seconds }) });
        if (kind === 'pause') snapshot.state = 'Paused';
        if (kind === 'play') snapshot.state = 'Playing';
        if (kind === 'seek') snapshot.position = seconds;
        send('Result', { commandId, ok: true }, frame.id);
        publish();
      });
      publish();
      return told;
    },
    leave() {
      clearInterval(ping);
      ws.close();
    },
  };
}

test('another device sees what the app plays, and pauses, seeks and resumes it', async ({ app, device }) => {
  const toggle = app.locator('[data-remote-toggle]');
  await toggle.click();
  await expect(toggle).toHaveAttribute('data-remote-connected', 'true');

  const other = await otherDevice();
  try {
    await expect.poll(() => other.names().filter((n) => n.includes('Cloud Booth')).length).toBe(1);
    await openPlaylist(app, 'Psytech 2024');
    await play(app, 'Alpha Drift');
    await expectAudible(device);
    await expect.poll(() => (other.last('Snapshot') ?? other.last('Room'))?.snapshot?.track?.title).toBe('Alpha Drift');

    await other.command('pause');
    await expectSilent(device);
    await other.command('seek', { seconds: 90 });
    await other.command('play');
    await expectAudible(device);
    await expectPosition(device, 90, 120);

    // Play straight after pause, before the app's page has heard of the pause. Five times: whether it has is a matter of luck.
    for (let i = 0; i < 5; i++) {
      await other.command('pause');
      await other.command('play');
      await expectAudible(device);
    }
  } finally {
    other.leave();
  }
});

test('the app shows what another device plays, and pauses, resumes, seeks and steps it', async ({ app, device }) => {
  const other = await otherDevice();
  try {
    const told = await other.plays('Laptop Song');
    const toggle = app.locator('[data-remote-toggle]');
    await toggle.click();
    await expect(toggle).toHaveAttribute('data-remote-connected', 'true');
    await expect(app.locator('[data-remote-strip]')).toContainText('Playing on Other device');
    await expect(app.locator('.player-title')).toHaveText('Laptop Song');

    // The button changes before the other device has answered: what it was told is what counts.
    const heard = (...kinds: string[]) => expect.poll(() => told.map((c) => c.kind)).toEqual(kinds);
    const button = app.locator('.player-toggle');
    await button.click();
    await heard('pause');
    await expect(button).toHaveAttribute('aria-label', 'Play');
    await button.click();
    await heard('pause', 'play');
    await expect(button).toHaveAttribute('aria-label', 'Pause');
    await app.locator('.player-seek').evaluate((el: HTMLInputElement) => {
      el.value = '500'; // of 1000: the middle of three minutes
      el.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await heard('pause', 'play', 'seek');
    await app.getByRole('button', { name: 'Next track' }).click();
    await heard('pause', 'play', 'seek', 'next');
    expect(told[2].seconds).toBeCloseTo(90, 0);
    expect(await device.output(), 'the app itself plays nothing').toBeFalsy();
  } finally {
    other.leave();
  }
});
