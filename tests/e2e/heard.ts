import type { Page } from '@playwright/test';

/**
 * What plays, whichever player it is: the DJ engine (the default) or the
 * `<audio>` element (Safari, iPhone and iPad, and the 'audio-element' project).
 * `src` is a `blob:` address once the track plays from its downloaded copy, and names the file either way.
 */
export const heard = (page: Page) =>
  page.evaluate(async () => {
    const player = await import('/player.js');
    const state = player.engineState();
    const el = player.element() as HTMLAudioElement | null;
    if (el) return { current: el.currentTime, paused: el.paused, src: el.currentSrc || el.src };
    return {
      current: player.position()?.current ?? -1,
      paused: state.paused as boolean,
      src: `${player.bufferState().source === 'cache' ? 'blob:' : ''}/api/proxy/drive/${state.fileId}`,
    };
  });

/** Keeps this page on `<audio>`: for what only an element has (its source, its rate, its errors, the spare one). */
export const useAudioElement = (page: Page) =>
  page.addInitScript(() => localStorage.setItem('player:engine', 'off'));
