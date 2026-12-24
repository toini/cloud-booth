import { expect } from '@playwright/test';
import { Device } from './device';

export const CAR_APP = 'io.github.toini.cloudbooth.car';
/** The car's own player. Without the storage permission it puts a "Missing permission." dialog over whatever the media app shows. */
const CAR_PLAYER = 'com.android.car.media.localmediaplayer';
const SERVICE = `${CAR_APP}/dev.tgd.media.PlaybackService`;

interface Node {
  text: string;
  description: string;
  id: string;
  x: number;
  y: number;
  top: number;
}

const unescape = (s: string) =>
  s.replace(/&#(\d+);/g, (_, n) => String.fromCodePoint(Number(n)))
    .replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');

/** The middle of the topmost visible view with this id. Each line's indent gives its parent, which its bounds are relative to. */
function buttonIn(tree: string, id: string): [number, number] | undefined {
  const parents: { indent: number; x: number; y: number; visible: boolean }[] = [];
  let found: [number, number] | undefined;
  for (const line of tree.split('\n')) {
    const view = /^( *)\S+\{\w+ ([VIG])\S* \S+ (-?\d+),(-?\d+)-(-?\d+),(-?\d+)(?: #\w+ \w+:id\/(\w+))?/.exec(line);
    if (!view) continue;
    const indent = view[1].length;
    while (parents.length && parents.at(-1)!.indent >= indent) parents.pop();
    const parent = parents.at(-1) ?? { x: 0, y: 0, visible: true };
    const [l, t, r, b] = view.slice(3, 7).map(Number);
    const visible = parent.visible && view[2] === 'V' && r > l && b > t;
    parents.push({ indent, x: parent.x + l, y: parent.y + t, visible });
    if (visible && view[7] === id) found = [Math.round(parent.x + (l + r) / 2), Math.round(parent.y + (t + b) / 2)];
  }
  return found;
}

/**
 * A car (Android Automotive OS). Our app has no pages there: the car's own media app shows our library and controls,
 * so the specs read and tap the screen through Android's UI dump.
 */
export class Car extends Device {
  constructor(serial: string) {
    super(serial, CAR_APP, CAR_APP);
  }

  /**
   * Also restarts the car's media app: it would wait for ever on its connection to the process that `pm clear` kills. Its own player,
   * which it starts with after a boot, gets its permission, and a restart to notice it.
   */
  override async reset(): Promise<void> {
    await this.shell(`pm grant --user current ${CAR_PLAYER} android.permission.READ_EXTERNAL_STORAGE; `
      + `am force-stop --user current ${CAR_PLAYER}`);
    await this.shell('am force-stop --user current com.android.car.media');
    await super.reset();
  }

  /** What is on the screen now, or nothing while it moves: with music playing the progress bar always does. */
  async screen(): Promise<Node[]> {
    const file = '/data/local/tmp/tgd-screen.xml';
    const xml = await this.shell(`rm -f ${file}; uiautomator dump ${file} >/dev/null 2>&1; cat ${file} 2>/dev/null || true`);
    return [...xml.matchAll(/<node [^>]*>/g)].map(([node]) => {
      const value = (name: string) => unescape(new RegExp(` ${name}="([^"]*)"`).exec(node)?.[1] ?? '');
      const [l, t, r, b] = [...value('bounds').matchAll(/\d+/g)].map(Number);
      return {
        text: value('text'),
        description: value('content-desc'),
        id: value('resource-id').split('/').pop()!,
        x: (l + r) / 2,
        y: (t + b) / 2,
        top: t,
      };
    });
  }

  /** Waits for a node by its text, its description or its id. */
  async find(name: string, timeout = 20_000): Promise<Node> {
    let found: Node | undefined;
    await expect.poll(async () => {
      const nodes = await this.screen();
      // Right after boot the car can still put its own default player over ours.
      if (nodes.some((n) => n.text === 'Local Media Player')) {
        console.warn("the car's own player took over; opening our library again");
        // Its dialog stays over our library until it is answered.
        const cancel = nodes.find((n) => n.text === 'Cancel');
        if (cancel) await this.shell(`input tap ${Math.round(cancel.x)} ${Math.round(cancel.y)}`);
        await this.openMedia();
      }
      found = nodes.find((n) => n.text === name || n.description === name || n.id === name);
      return found ? name : nodes.map((n) => n.text).filter(Boolean).join(' | ');
    }, { timeout, message: `"${name}" on the car's screen` }).toBe(name);
    return found!;
  }

  async tap(name: string): Promise<void> {
    let { x, y } = await this.find(name);
    // The bar of what plays covers the end of a list: scroll what is under it up, as a person would.
    const bar = (await this.screen()).find((n) => n.id === 'minimized_playback_controls');
    if (bar && y > bar.top) {
      await this.shell(`input swipe ${Math.round(x)} ${bar.top - 40} ${Math.round(x)} ${bar.top - 290} 800`);
      ({ x, y } = await this.find(name));
      expect(y, `"${name}" is above the player bar`).toBeLessThan(bar.top);
    }
    await this.shell(`input tap ${Math.round(x)} ${Math.round(y)}`);
  }

  /**
   * Presses the middle of a control of the car's player by its id, also while music plays: the view tree has no texts, but unlike the
   * UI dump it does not wait for a still screen.
   */
  async press(id: 'play_pause_stop' | 'skip_next' | 'skip_prev' | 'playback_seek_bar'): Promise<void> {
    let at: [number, number] | undefined;
    await expect.poll(async () => (at = buttonIn(await this.shell('dumpsys activity com.android.car.media'), id)),
      { message: `the "${id}" button in the car's player` }).toBeTruthy();
    await this.shell(`input tap ${at![0]} ${at![1]}`);
  }

  /** Our app's sign-in screen, as the car's "Sign in" and settings buttons open it. */
  async openSignIn(extras: Record<string, string> = {}, pair = false): Promise<void> {
    const args = Object.entries(extras).flatMap(([k, v]) => ['--es', k, v]);
    await this.adb('shell', 'am', 'start', '-W', '--user', 'current', '-n', `${CAR_APP}/dev.tgd.automotive.SignInActivity`,
      ...(pair ? ['--ez', 'pair', 'true'] : []), ...args);
  }

  /** Types into the car's search. The box can miss the first letters while it opens: then once more, from empty. */
  async search(query: string): Promise<void> {
    await this.tap('Search');
    for (let tries = 0; tries < 3; tries++) {
      await this.shell(`input text "${query.replaceAll(' ', '%s')}"`);
      if (await this.find(query, 5000).then(() => true, () => false)) return;
      await this.shell(`input keyevent KEYCODE_MOVE_END ${'KEYCODE_DEL '.repeat(query.length)}`);
    }
    throw new Error(`the car's search does not take "${query}"`);
  }

  /** A voice request, as an assistant sends it: the emulator has none, so a debug build passes it on. */
  async say(phrase: string, names: Record<string, string> = {}): Promise<void> {
    const extras = Object.entries({ say: phrase, ...names }).flatMap(([k, v]) => ['--es', k, `'${v}'`]);
    // NEW_TASK | CLEAR_TASK: a screen still open from the request before would only come to the front.
    await this.adb('shell', 'am', 'start', '-W', '--user', 'current', '-f', '0x10008000', '-n',
      `${CAR_APP}/dev.tgd.automotive.SignInActivity`, ...extras);
  }

  /**
   * The car's media app, showing our library. On the emulator that process now and then hangs in the system's own start-up
   * code ("Thread not suspended"), before it has connected to us: with no window after 8 s it is started once more.
   */
  async openMedia(): Promise<void> {
    for (const lastTry of [false, true]) {
      await this.shell('am start --user current -a android.car.intent.action.MEDIA_TEMPLATE '
        + `--es android.car.intent.extra.MEDIA_COMPONENT ${SERVICE}`);
      const opened = expect.poll(async () => /mCurrentFocus=.*com\.android\.car\.media/.test(await this.shell('dumpsys window')),
        { timeout: 8000, message: "the car's media app has a window" }).toBe(true);
      if (lastTry || (await opened.then(() => true, () => false))) return opened;
      console.warn("the car's media app did not open; starting it again");
      await this.shell('am force-stop --user current com.android.car.media');
    }
  }
}
