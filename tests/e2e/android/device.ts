import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { chromium, expect, type Browser, type Page } from '@playwright/test';

const run = promisify(execFile);

/** The phone, tablet and TV app. The car's is an app of its own (car.ts). */
export const APP = 'io.github.toini.cloudbooth';
const ACTIVITY = `${APP}/dev.dioxus.main.MainActivity`;

/** What the system's media controls (lock screen, notification, watch) know about the app's playback. */
export interface Session {
  state: string;
  positionMs: number;
  title: string;
  artist: string;
}

/** What the mixer plays for the app: frames taken from its AudioTrack, and the output's recent power (dBFS, 50 ms each; none in silence). */
export interface Output {
  frames: number;
  power: number[];
}

/** android.media.session.PlaybackState's constants. */
const STATES = ['NONE', 'STOPPED', 'PAUSED', 'PLAYING', 'FAST_FORWARDING', 'REWINDING', 'BUFFERING', 'ERROR'];

/**
 * One Android emulator, driven through adb, with the app's WebView as a Playwright page over its DevTools socket.
 *
 * Every adb call names the serial, and only emulators are accepted: a developer's own phone or tablet may be
 * attached to the same adb server, and these tests clear the app's data.
 */
export class Device {
  private browser?: Browser;
  private forwarded?: string;

  constructor(readonly serial: string, readonly app = APP, readonly playbackProcess = `${app}:playback`) {
    if (!/^emulator-\d+$/.test(serial)) {
      throw new Error(`ANDROID_SERIAL must name an emulator (emulator-<port>), not "${serial}"`);
    }
  }

  async adb(...args: string[]): Promise<string> {
    const { stdout } = await run('adb', ['-s', this.serial, ...args], {
      timeout: 180_000,
      maxBuffer: 64 * 1024 * 1024,
    });
    return stdout;
  }

  shell(command: string): Promise<string> {
    return this.adb('shell', command);
  }

  /** A fresh install's state: no sign-in, no cache, and an empty log. */
  async reset(): Promise<void> {
    await this.detach();
    await this.adb('logcat', '-b', 'all', '-c');
    // A test that ran out of time may have left the network off.
    if ((await this.shell('cmd connectivity airplane-mode')).includes('enabled')) {
      await this.shell('cmd connectivity airplane-mode disable');
      await expect.poll(() => this.online(), { timeout: 30_000 }).toBe(true);
    }
    await this.shell(`pm clear --user current ${this.app}`);
    // `pm clear` answers before it is done: a last force-stop follows, which would kill an app started right away.
    const stopped = new RegExp(`Force stopping ${this.app} .*: clearApplicationUserData`);
    await expect.poll(async () => stopped.test(await this.adb('logcat', '-d').catch(() => '')), { message: 'the data is cleared' }).toBe(true);
    await this.adb('logcat', '-b', 'all', '-c');
  }

  /** Starts the app (or brings it to the front) and returns its page. */
  async launch(extras: Record<string, string> = {}): Promise<Page> {
    const args = Object.entries(extras).flatMap(([k, v]) => ['--es', k, v]);
    await this.adb('shell', 'am', 'start', '-W', '-n', ACTIVITY, ...args);
    return this.attach();
  }

  /** The UI process's pid ("" when it is not running). The media service is a process of its own. */
  async pid(process = this.app): Promise<string> {
    return (await this.shell(`pidof ${process} || true`)).trim();
  }

  /** Connects to the WebView of the running UI process. A restarted app has a new one: attach again. */
  async attach(timeoutMs = 30_000): Promise<Page> {
    await this.detach();
    const deadline = Date.now() + timeoutMs;
    let last: unknown;
    while (Date.now() < deadline) {
      try {
        const pid = await this.pid();
        if (!pid) throw new Error('the app is not running');
        this.forwarded = (await this.adb('forward', 'tcp:0', `localabstract:webview_devtools_remote_${pid}`)).trim();
        await this.started(this.forwarded);
        // A WebView has no browser contexts, so Playwright's default overrides (downloads, media) are refused.
        this.browser = await chromium.connectOverCDP(`http://127.0.0.1:${this.forwarded}`, {
          noDefaults: true,
          timeout: 10_000,
        });
        const page = this.browser.contexts()[0]?.pages()[0];
        if (!page) throw new Error('the WebView has no page yet');
        return page;
      } catch (e) {
        last = e;
        await this.detach();
        await new Promise((r) => setTimeout(r, 250));
      }
    }
    throw new Error(`could not attach to the app's WebView: ${last}`);
  }

  /**
   * Waits until the app has drawn its page: it has its own title then. Asked over HTTP, without attaching, because
   * Playwright pauses a page it attaches to, and a page that was still loading may never have gone on.
   */
  private async started(port: string): Promise<void> {
    const pages = await fetch(`http://127.0.0.1:${port}/json`).then((r) => r.json()) as { type: string; title: string }[];
    const title = pages.find((p) => p.type === 'page')?.title;
    if (!title || title === 'Dioxus app') throw new Error(`the app has not drawn its page (title "${title ?? ''}"); nothing was attached to it`);
  }

  async detach(): Promise<void> {
    await this.browser?.close().catch(() => {});
    this.browser = undefined;
    if (this.forwarded) await this.adb('forward', '--remove', `tcp:${this.forwarded}`).catch(() => {});
    this.forwarded = undefined;
  }

  /** The app's media session as the system sees it, or null when it has none. */
  async session(): Promise<Session | null> {
    const dump = await this.shell('dumpsys media_session');
    const at = dump.indexOf(`package=${this.app}\n`);
    if (at < 0) return null;
    const block = dump.slice(at, at + 3000);
    // `PLAYING(3)`, or on Android 13 the number alone.
    const state = /state=PlaybackState \{state=(?:[A-Z_]+\()?(\d+)\)?, position=(-?\d+)/.exec(block);
    if (!state) return null;
    const [title = '', artist = ''] = /description=(.*)/.exec(block)?.[1].split(', ') ?? [];
    return { state: STATES[Number(state[1])] ?? state[1], positionMs: Number(state[2]), title, artist };
  }

  /** Whether the app's media session describes a track to the system, even one with no title. */
  async hasMetadata(): Promise<boolean> {
    const dump = await this.shell('dumpsys media_session');
    const at = dump.indexOf(`package=${this.app}\n`);
    const metadata = at < 0 ? undefined : /metadata: ?(.*)/.exec(dump.slice(at))?.[1];
    if (metadata === undefined) throw new Error('the app has no media session');
    // `null` when none was ever set, `size=0` once it was set to none.
    return !/^(null|size=0,)/.test(metadata);
  }

  /** The mixer's view of the app's active AudioTrack, or null when none is playing. */
  async output(): Promise<Output | null> {
    const pid = await this.pid(this.playbackProcess);
    if (!pid) return null;
    const dump = await this.shell('dumpsys media.audio_flinger');
    // The client is `pid/uid` on Android 16 and the pid alone on 14.
    const track = new RegExp(`^.*\\byes\\s+${pid}[/\\s].*$`, 'm');
    const thread = dump.split(/^(?=Output thread )/m).find((t) => track.test(t));
    if (!thread) return null;
    const row = track.exec(thread)![0];
    // … Server FrmCnt FrmRdy F …: the frames the mixer has consumed, in hex. F is `f` while the track's buffer first fills.
    const frames = /\s([0-9A-F]{8})\s+\d+\s+\d+\s+[A-Za-z]\s/.exec(row);
    if (!frames) throw new Error(`cannot read the frame counter from: ${row}`);
    const history = thread.split(/Signal power history.*:\n/)[1] ?? '';
    const power: number[] = [];
    for (const line of history.split('\n')) {
      const values = /^\s*\d\d-\d\d \d\d:\d\d:\d\d\.\d+:(.*)$/.exec(line)?.[1];
      if (values === undefined) break;
      // Silence is written as -inf or left out; brackets and sums mark the signal's edges.
      for (const v of values.replace(/sum\(.*/, '').matchAll(/-(?:inf|\d+\.\d+)/g)) power.push(v[0] === '-inf' ? -Infinity : Number(v[0]));
    }
    return { frames: parseInt(frames[1], 16), power };
  }

  /**
   * Breaks in the sound of the last ten seconds, in the mixer's record of its level every 50 ms: the lines where the
   * signal stopped (`]`), started (`[`) or was next to nothing.
   */
  // Android 14 keeps only this record, and doesn't name its resolution.
  async breaks(): Promise<string[]> {
    const pid = await this.pid(this.playbackProcess);
    const dump = await this.shell('dumpsys media.audio_flinger');
    const thread = dump.split(/^(?=Output thread )/m).find((t) => new RegExp(`^.*\\byes\\s+${pid}[/\\s].*$`, 'm').test(t));
    const lines = /Signal power history(?: \(resolution: 50\.0 ms\))?:\n((?:\s*\d\d-\d\d .*\n)+)/.exec(thread ?? '')?.[1].trimEnd().split('\n');
    if (!lines) throw new Error('no record of the sound: nothing plays, or the dump looks different');
    return lines.filter((l) => /[[\]]/.test(l) || [...l.matchAll(/-(\d+\.\d+|inf)/g)].some((m) => m[1] === 'inf' || Number(m[1]) > 75));
  }

  /** Crashes of the app's processes since the last reset: a Java exception, a Rust panic's abort, a native signal. */
  async crashes(): Promise<string> {
    const log = await this.adb('logcat', '-b', 'crash', '-d', '-v', 'brief');
    return log.includes(this.app) ? log : '';
  }

  /** A media key, as a headset, a keyboard or the lock screen sends it: to the media session, not to the page. */
  mediaKey(key: 'play' | 'pause' | 'play-pause' | 'next' | 'previous'): Promise<string> {
    return this.shell(`cmd media_session dispatch ${key}`);
  }

  /** A key of the TV's remote: DPAD_DOWN, DPAD_CENTER, BACK … It goes to what has the focus. */
  key(name: string): Promise<string> {
    return this.shell(`input keyevent KEYCODE_${name}`);
  }

  /** Whether this is a TV: the screen is driven with a remote. */
  async isTv(): Promise<boolean> {
    return (await this.shell('pm list features')).includes('android.software.leanback');
  }

  /** Whether the device reaches the machine it runs on. */
  async online(): Promise<boolean> {
    return (await this.shell('ping -c 1 -W 1 10.0.2.2 || true')).includes('1 received');
  }

  /** Whether the app's activity is the one in front. */
  async inFront(): Promise<boolean> {
    const dump = await this.shell('dumpsys activity activities');
    return new RegExp(`(topResumedActivity|ResumedActivity)[=:].*${this.app}/`).test(dump);
  }

  screenshot(): Promise<Buffer> {
    return run('adb', ['-s', this.serial, 'exec-out', 'screencap', '-p'], {
      encoding: 'buffer',
      maxBuffer: 64 * 1024 * 1024,
      timeout: 30_000,
    }).then((r) => r.stdout);
  }
}
