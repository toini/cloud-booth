// The bridge from Rust to the JS modules that stay JS (crates/app/assets).
//
// They must be the very module instances the e2e suite gets from
// import('/player.js'), so they are imported by absolute URL at run time. A
// static import would not do: dx's release build bundles this file with
// esbuild, which cannot resolve '/player.js' and then ships the app without its
// wasm-bindgen snippets. An import() of a variable is left alone.

const urls = {
    player: '/player.js',
    waveform: '/waveform.js',
    remember: '/remember.js',
    idb: '/idb-cache.js',
    cast: '/cast.js',
    remote: '/remote.js',
};
const m = {};

/** Imports every module once, before the app starts. */
export async function loadGlue() {
    await Promise.all(Object.entries(urls).map(async ([name, url]) => {
        try {
            m[name] = await import(url);
        } catch (e) {
            console.error(`[glue] could not load ${url}`, e);
        }
    }));
}

const mod = (name) => {
    const found = m[name];
    if (!found) throw new Error(`${urls[name]} is not loaded`);
    return found;
};

export const player_init = (d) => mod('player').init(d);
export const player_play = (id, url, start, stop, rebound) => mod('player').play(id, url, start, stop, rebound);
export const player_cue = (id, url, position) => mod('player').cue(id, url, position);
export const player_pause = () => mod('player').pause();
export const player_stop = () => mod('player').stop();
export const player_resume = () => mod('player').resume();
export const player_seek = (s) => mod('player').seek(s);
export const player_set_bounds = (stop) => mod('player').setBounds(stop);
export const player_plan = (current, next) => mod('player').plan(current, next);
export const player_set_mixer = (m) => mod('player').setMixer(m);
export const player_mixer_tempo = () => mod('player').mixerTempo();
export const player_element = () => mod('player').element();
export const player_position = () => mod('player').position();

export const waveform_cached_peaks = (id) => mod('waveform').cachedPeaks(id);
export const waveform_compute_peaks = (url, id, d) => mod('waveform').computePeaks(url, id, d);
export const waveform_compute_compressed_peaks = (url, token, id, d) =>
    mod('waveform').computeCompressedPeaks(url, token, id, d);
export const waveform_set_peaks = (peaks, id) => mod('waveform').setPeaks(peaks, id);
export const waveform_mount = (container, media, peaks, duration, markers, range, d, id) =>
    mod('waveform').mount(container, media, peaks, duration, markers, range, d, id);
export const waveform_set_time = (s) => mod('waveform').setTime(s);
export const waveform_cancel_sampling = () => mod('waveform').cancelSampling();
export const waveform_destroy = () => mod('waveform').destroy();

export const remember_folder_open = (name) => mod('remember').folderOpen(name);
export const remember_read_playback = () => mod('remember').readPlayback();
export const remember_forget_playback = () => mod('remember').forgetPlayback();
export const remember_playback = (json, element, restored) => mod('remember').rememberPlayback(json, element, restored);
export const remember_save_position = (s) => mod('remember').savePlaybackPosition(s);

export const idb_get = (key) => mod('idb').get(key);
export const idb_set = (key, bytes) => mod('idb').set(key, bytes);
export const idb_remove = (key) => mod('idb').remove(key);

export const cast_init = (d) => mod('cast').init(d);
export const cast_connect = () => mod('cast').connect();
export const cast_disconnect = () => mod('cast').disconnect();
export const cast_load = (id, url, contentType, title, artist, start) =>
    mod('cast').load(id, url, contentType, title, artist, start);
export const cast_mint_ticket = (id, token, expiresAt) => mod('cast').mintTicket(id, token, expiresAt);
export const cast_renew_ticket = (ticket, renewKey, token, expiresAt) =>
    mod('cast').renewTicket(ticket, renewKey, token, expiresAt);
export const cast_revoke_ticket = (ticket, renewKey) => mod('cast').revokeTicket(ticket, renewKey);
export const cast_play_or_pause = () => mod('cast').playOrPause();
export const cast_stop = () => mod('cast').stop();
export const cast_seek = (s) => mod('cast').seek(s);

export const remote_is_enabled = () => mod('remote').isEnabled();
export const remote_set_enabled = (on) => mod('remote').setEnabled(on);
export const remote_identity = () => mod('remote').identity();
export const remote_watch_visibility = (d) => mod('remote').watchVisibility(d);
export const remote_idle_timeouts = () => mod('remote').idleTimeouts();
