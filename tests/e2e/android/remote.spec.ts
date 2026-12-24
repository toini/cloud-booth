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
