// A stand-in for the parts of the Drive v3 API the Android media app uses, for running it on an
// emulator against `cargo run -p server` in Development (docs/decisions/20261220-52, implementation
// notes), and for the Android e2e suite (playwright.android.config.ts). It serves the e2e fixture
// collection (fixtures/collection.nml) and generated audio in each file's own format, with Range support.
//
// The app calls it directly (files.list, files.get, about) with the dev access token, and the
// server's cast relay reaches it through `Drive__FilesEndpoint=http://127.0.0.1:<port>/drive/v3/files`.
// Only the tokens in FAKE_DRIVE_TOKEN (comma-separated) are accepted, those RemoteAuth__FakeUsers maps.
//
// The specs read and steer it through /__control/*:
//   GET  requests     what was asked since the last reset: [{ id, range, bytes }] per media request
//   POST reset        forgets the requests, the delay and what the app saved
//   POST nml-delay?ms=  every collection.nml download waits this long, as a real one of 20 MB does
//   GET  token        which of the tokens was used last: { index }
//   POST expire-token?index=  that token is refused from now on, as an hour-old one is
//   POST fail?status=   every Drive answer is this error
//   POST discover-collection  collection.nml is discover-collection.nml, the web's Discover fixture
//   POST edit-collection  Traktor saved collection.nml again: a newer date, and "Psytech 2024" has " (edited)" after its name
//   POST large-library  6,054 audio files and 6,238 folders, and answers as slow as Drive's for a library that size
//   POST large-collection  6,000 more tracks in collection.nml, with made-up names and in no playlist, and their files
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const PORT = Number(process.env.FAKE_DRIVE_PORT ?? 5390);
const TOKENS = (process.env.FAKE_DRIVE_TOKEN ?? 'fixture-access-token').split(',');
const SECONDS = Number(process.env.FAKE_DRIVE_WAV_SECONDS ?? 180);
const here = dirname(fileURLToPath(import.meta.url));
const nmlFixture = (name) => readFileSync(join(here, 'fixtures', name));
/**
 * Two tracks the DJ engine can mix, 40 seconds each at 120 and 126 BPM with the grid at 0:00, in a playlist of their own. A mix
 * lasts 16 beats and ends on the last one, so it starts 32 seconds into the first. The second has a load cue on its 16th beat,
 * 7.6 seconds in. Only here: the web specs count the tracks.
 */
const MIX = { 'mix-one': ['Mix One', 120], 'mix-two': ['Mix Two', 126, 7619.05] };
const mixEntries = Object.entries(MIX).map(([file, [title, bpm, cue]]) => `
    <ENTRY MODIFIED_DATE="2026/8/1" TITLE="${title}" ARTIST="Mix Artist">
      <LOCATION DIR="/:Music/:Gig/:" FILE="${file}.wav" VOLUME="Macintosh HD"></LOCATION>
      <INFO BITRATE="128000" PLAYTIME="40" PLAYTIME_FLOAT="40.0" FILESIZE="625"></INFO>
      <TEMPO BPM="${bpm}.000000"></TEMPO>
      <CUE_V2 NAME="AutoGrid" DISPL_ORDER="0" TYPE="4" START="0.0" LEN="0.0" REPEATS="-1" HOTCUE="-1"><GRID BPM="${bpm}.0"></GRID></CUE_V2>${cue ? `
      <CUE_V2 NAME="n.n." DISPL_ORDER="0" TYPE="3" START="${cue}" LEN="0.0" REPEATS="-1" HOTCUE="0"></CUE_V2>` : ''}
    </ENTRY>`).join('');
const mixPlaylist = `<NODE TYPE="PLAYLIST" NAME="Beat Mix">
          <PLAYLIST ENTRIES="2" TYPE="LIST" UUID="0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f70">${Object.keys(MIX).map((file) => `
            <ENTRY><PRIMARYKEY TYPE="TRACK" KEY="Macintosh HD/:Music/:Gig/:${file}.wav"></PRIMARYKEY></ENTRY>`).join('')}
          </PLAYLIST>
        </NODE>
        `;
const NML = Buffer.from(nmlFixture('collection.nml').toString('utf8')
  .replace('\n  </COLLECTION>', `${mixEntries}\n  </COLLECTION>`)
  .replace('<NODE TYPE="PLAYLIST" NAME="Gig Prep">', (node) => mixPlaylist + node));

const FOLDER_MIME = 'application/vnd.google-apps.folder';
const FOLDERS = {
  'folder-sets': 'Sets',
  'folder-archive': 'Archive',
  'folder-gig': 'Gig',
  'folder-tk-3': 'Traktor 3.11.1',
  'folder-tk-40': 'Traktor 4.0.0',
  'folder-tk-441': 'Traktor 4.4.1',
  'folder-tk-441-backup': 'Backup',
};
// The backup is the newest on purpose: the app must still pick Traktor 4.4.1 (as drive-mock.ts).
const COLLECTIONS = [
  { id: 'nml-backup', parents: ['folder-tk-441-backup'], modifiedTime: '2026-08-15T10:00:00.000Z' },
  { id: 'nml-v3', parents: ['folder-tk-3'], modifiedTime: '2024-01-01T10:00:00.000Z' },
  { id: 'nml-v441', parents: ['folder-tk-441'], modifiedTime: '2026-07-27T10:00:00.000Z' },
  { id: 'nml-v40', parents: ['folder-tk-40'], modifiedTime: '2025-06-01T10:00:00.000Z' },
].map((c) => ({ ...c, name: 'collection.nml', mimeType: 'application/xml' }));
const live = COLLECTIONS.find((c) => c.id === 'nml-v441');
const LIVE_DATE = live.modifiedTime;
// drive-mock.ts's DRIVE_FILES.
const AUDIO = [
  ['drive-alpha-sets', 'alpha.wav', 'audio/wav', 'folder-sets'],
  ['drive-beta', 'beta.wav', 'audio/wav', 'folder-sets'],
  ['drive-gamma', 'gamma.wav', 'audio/wav', 'folder-sets'],
  ['drive-alpha-archive', 'alpha.wav', 'audio/wav', 'folder-archive'],
  ['drive-delta', 'delta.wav', 'audio/wav', 'folder-archive'],
  ['drive-z11-3', 'Z11-3 2021-09-17.mp3', 'audio/mpeg', 'folder-sets'],
  ['drive-c4-2026', 'C4 2026-08-16.wav', 'audio/wav', 'folder-sets'],
  ['drive-gig-one', 'gig-one.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-gig-two', 'gig-two.flac', 'audio/flac', 'folder-gig'],
  ['drive-gig-three', 'gig-three.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-gig-four', 'gig-four.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-gig-exit', 'gig-exit.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-gig-gas-chamber', 'gig-gas-chamber.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-silent', 'silent.wav', 'audio/wav', 'folder-gig'],
  ['drive-cafe', 'Café Noir.wav', 'audio/wav', 'folder-gig'],
  ['drive-usb', 'usb-anthem.mp3', 'audio/mpeg', 'folder-gig'],
  ['drive-mix-one', 'mix-one.wav', 'audio/wav', 'folder-gig'],
  ['drive-mix-two', 'mix-two.wav', 'audio/wav', 'folder-gig'],
].map(([id, name, mimeType, parent]) => ({ id, name, mimeType, parents: [parent] }));

/** 16-bit mono PCM, a slow two-tone pattern so a human can hear which file plays. */
function makeWav(seconds, hz, sampleRate = 8000) {
  const samples = seconds * sampleRate;
  const data = Buffer.alloc(samples * 2);
  for (let i = 0; i < samples; i++) {
    const f = Math.floor(i / sampleRate) % 2 === 0 ? hz : hz * 1.5;
    data.writeInt16LE(Math.round(Math.sin((2 * Math.PI * f * i) / sampleRate) * 6000), i * 2);
  }
  const h = Buffer.alloc(44);
  h.write('RIFF', 0);
  h.writeUInt32LE(36 + data.length, 4);
  h.write('WAVE', 8);
  h.write('fmt ', 12);
  h.writeUInt32LE(16, 16);
  h.writeUInt16LE(1, 20);
  h.writeUInt16LE(1, 22);
  h.writeUInt32LE(sampleRate, 24);
  h.writeUInt32LE(sampleRate * 2, 28);
  h.writeUInt16LE(2, 32);
  h.writeUInt16LE(16, 34);
  h.write('data', 36);
  h.writeUInt32LE(data.length, 40);
  return Buffer.concat([h, data]);
}
const fixture = (name) => readFileSync(join(here, 'fixtures', 'audio', name));
/** Ten seconds of constant-bitrate MP3 frames that stand alone, so copies end to end are one long file. */
const makeMp3 = (seconds) => Buffer.concat(Array(Math.ceil(seconds / 10)).fill(fixture('tone.mp3')));
/** The recorded set is two hours long, as in the collection; the tracks to mix are short, to reach the mix soon. */
const LONG = { 'drive-z11-3': 7200, 'drive-mix-one': 40, 'drive-mix-two': 40 };

const bodies = new Map();
const audioFile = (id) => [...AUDIO, ...MORE_AUDIO].find((f) => f.id === id);
/** A file's bytes, in the format its name says. */
function audioFor(id) {
  if (!bodies.has(id)) {
    const { name } = audioFile(id);
    const seconds = LONG[id] ?? SECONDS;
    const body = name.endsWith('.mp3') ? makeMp3(seconds)
      : name.endsWith('.flac') ? fixture('tone.flac')
      : makeWav(seconds, 220 + (bodies.size % 6) * 55);
    bodies.set(id, body);
  }
  return bodies.get(id);
}
let requests = [];
let nmlDelayMs = 0;
let large = false;
let moreFiles = false;
let failStatus = 0;
let lastToken = '';
let expiredToken = null;
let nml = NML;

/** Files no playlist holds, dated evenly from 2010 to 2026: the app lists in parts by date. */
const filler = (count, make) => Array.from({ length: count }, (_, i) => ({
  ...make(i),
  modifiedTime: new Date(Date.UTC(2010, 0, 1) + (i / count) * 16 * 365.25 * 86_400_000).toISOString(),
}));
const MORE_AUDIO = filler(6054 - AUDIO.length, (i) => (
  { id: `more-${i}`, name: `more-${i}.mp3`, mimeType: 'audio/mpeg', parents: [`more-folder-${i}`] }));
const MORE_FOLDERS = filler(6238 - Object.keys(FOLDERS).length, (i) => (
  { id: `more-folder-${i}`, name: `More ${i}`, mimeType: FOLDER_MIME }));
/** The first of those files as tracks: "Velvet Harbour 17" by "Copper Heron" on "Tin Kite". No playlist holds them. */
const FIRST = ['Velvet', 'Hollow', 'Paper', 'Amber', 'Quiet', 'Broken', 'Northern', 'Electric', 'Salt', 'Golden'];
const SECOND = ['Harbour', 'Engine', 'Meadow', 'Signal', 'Lantern', 'River', 'Station', 'Window', 'Orbit', 'Garden'];
const LARGE_NML = () => Buffer.from(NML.toString('utf8').replace('\n  </COLLECTION>', () => `${Array.from({ length: 6000 }, (_, i) => {
  const pick = (words, by) => words[Math.floor(i / by) % words.length];
  return `
    <ENTRY MODIFIED_DATE="2026/8/1" TITLE="${pick(FIRST, 1)} ${pick(SECOND, 10)} ${i}" ARTIST="${pick(FIRST, 7)} ${pick(SECOND, 3)}">
      <LOCATION DIR="/:More ${i}/:" FILE="more-${i}.mp3" VOLUME="Macintosh HD"></LOCATION>
      <ALBUM TITLE="${pick(SECOND, 13)} Tapes"></ALBUM>
      <INFO BITRATE="320000" GENRE="${pick(FIRST, 600)} House" LABEL="${pick(FIRST, 50)} Records" COMMENT="${pick(SECOND, 29)} mix" KEY="${i % 12 + 1}m" PLAYTIME="300" PLAYTIME_FLOAT="300.0" RANKING="${i % 6 * 51}" IMPORT_DATE="${2010 + i % 16}/3/1" FILESIZE="12000"></INFO>
      <TEMPO BPM="${110 + i % 40}.000000"></TEMPO>
    </ENTRY>`;
}).join('')}\n  </COLLECTION>`));
/** How long Drive takes to answer, in a large library: measured on a real one. */
function answerMs(path, q) {
  if (!large || path.startsWith('/upload')) return 0;
  if (q.includes("name = '")) return 600; // also names a mimeType
  return q.includes('mimeType') ? 7000 : 300; // a page of a listing
}

const json = (res, status, body) => {
  res.writeHead(status, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(body));
};

function list(q) {
  const names = [...q.matchAll(/name = '((?:[^'\\]|\\.)*)'/g)].map((m) => m[1].replace(/\\'/g, "'"));
  if (names.length) return [...COLLECTIONS, ...AUDIO].filter((f) => names.includes(f.name));
  // The app lists in parts by date; what the playlists hold dates from 2024.
  const parts = [...q.matchAll(/modifiedTime (>=|<) '([^']+)'/g)];
  const inPart = ({ modifiedTime = '2024-06-01T00:00:00Z' }) =>
    parts.every(([, op, at]) => (op === '<' ? modifiedTime < at : modifiedTime >= at));
  if (q.includes("mimeType contains 'audio/'")) return [...AUDIO, ...(moreFiles ? MORE_AUDIO : [])].filter(inPart);
  if (q.includes(`mimeType = '${FOLDER_MIME}'`)) {
    const folders = Object.entries(FOLDERS).map(([id, name]) => ({ id, name, mimeType: FOLDER_MIME }));
    return [...folders, ...(moreFiles ? MORE_FOLDERS : [])].filter(inPart);
  }
  return [];
}

function media(req, res, id) {
  const body = id.startsWith('nml-') ? nml : audioFile(id) ? audioFor(id) : null;
  if (!body) return json(res, 404, { error: { code: 404, message: 'File not found' } });
  const type = (COLLECTIONS.find((f) => f.id === id) ?? audioFile(id)).mimeType;
  const note = (bytes) => requests.push({ id, range: req.headers.range ?? '', bytes });
  const range = /bytes=(\d+)-(\d*)/.exec(req.headers.range ?? '');
  if (range) {
    const start = Number(range[1]);
    const end = Math.min(range[2] ? Number(range[2]) : body.length - 1, body.length - 1);
    if (start >= body.length) {
      res.writeHead(416, { 'Content-Range': `bytes */${body.length}` });
      return res.end();
    }
    note(end - start + 1);
    res.writeHead(206, {
      'Content-Type': type,
      'Content-Range': `bytes ${start}-${end}/${body.length}`,
      'Content-Length': end - start + 1,
    });
    return res.end(req.method === 'HEAD' ? undefined : body.subarray(start, end + 1));
  }
  note(body.length);
  res.writeHead(200, { 'Content-Type': type, 'Content-Length': body.length });
  res.end(req.method === 'HEAD' ? undefined : body);
}

const appData = new Map();

/** Google keeps an idle connection open for minutes. Node closes it after 6 s, and a request sent at that moment is lost. */
const KEEP_OPEN = { keepAliveTimeout: 240_000 };

createServer(KEEP_OPEN, (req, res) => {
  const url = new URL(req.url, `http://localhost:${PORT}`);
  const path = url.pathname;
  if (path === '/__control/requests') return json(res, 200, requests);
  if (path === '/__control/reset') {
    requests = [];
    nmlDelayMs = 0;
    large = false;
    moreFiles = false;
    failStatus = 0;
    expiredToken = null;
    nml = NML;
    live.modifiedTime = LIVE_DATE;
    appData.clear();
    return json(res, 200, {});
  }
  if (path === '/__control/nml-delay') {
    nmlDelayMs = Number(url.searchParams.get('ms'));
    return json(res, 200, {});
  }
  if (path === '/__control/token') return json(res, 200, { index: TOKENS.indexOf(lastToken) });
  if (path === '/__control/expire-token') {
    expiredToken = TOKENS[Number(url.searchParams.get('index'))];
    return json(res, 200, {});
  }
  if (path === '/__control/fail') {
    failStatus = Number(url.searchParams.get('status'));
    return json(res, 200, {});
  }
  if (path === '/__control/discover-collection') {
    nml = nmlFixture('discover-collection.nml');
    return json(res, 200, {});
  }
  if (path === '/__control/edit-collection') {
    nml = Buffer.from(NML.toString('utf8').replaceAll('NAME="Psytech 2024"', 'NAME="Psytech 2024 (edited)"'));
    live.modifiedTime = '2026-08-01T10:00:00.000Z';
    return json(res, 200, {});
  }
  if (path === '/__control/large-library') {
    large = moreFiles = true;
    return json(res, 200, {});
  }
  if (path === '/__control/large-collection') {
    moreFiles = true;
    nml = LARGE_NML();
    return json(res, 200, {});
  }
  const wait = answerMs(path, url.searchParams.get('q') ?? '');
  if (wait) setTimeout(() => answer(req, res, url, path), wait);
  else answer(req, res, url, path);
}).listen(PORT, () => console.log(`fake Drive on ${PORT}`));

function answer(req, res, url, path) {
  // Never the Authorization value itself.
  console.log(`${req.method} ${path}${url.search.length > 0 ? ' (query)' : ''} range=${req.headers.range ?? '-'}`);
  const token = TOKENS.find((t) => req.headers.authorization === `Bearer ${t}`);
  if (!token || token === expiredToken) {
    return json(res, 401, { error: { code: 401, message: 'Invalid Credentials' } });
  }
  lastToken = token;
  if (failStatus) return json(res, failStatus, { error: { code: failStatus, message: 'Backend Error' } });
  if (path === '/drive/v3/about') {
    return json(res, 200, { user: { permissionId: 'toni', emailAddress: 'toni@example.com' } });
  }
  // Discover's own files (appDataFolder), kept until the next reset.
  if (path.startsWith('/upload/drive/v3/files')) {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString('utf8');
      const id = path.split('/')[5] ?? `app-${appData.size + 1}`;
      if (req.method === 'PATCH') {
        appData.set(id, { ...appData.get(id), body });
      } else {
        const [, metadata, content] = body.split(/--tgd-discover-boundary(?:--)?\r\n/).map((p) => p.split('\r\n\r\n').slice(1).join('\r\n\r\n').replace(/\r\n$/, ''));
        appData.set(id, { name: JSON.parse(metadata).name, body: content });
      }
      json(res, 200, { id });
    });
    return;
  }
  if (path === '/drive/v3/files' && url.searchParams.get('spaces') === 'appDataFolder') {
    return json(res, 200, { files: [...appData].map(([id, f]) => ({ id, name: f.name, modifiedTime: '2026-01-01T00:00:00Z' })) });
  }
  if (path === '/drive/v3/files') {
    const files = list(url.searchParams.get('q') ?? '');
    const from = Number(url.searchParams.get('pageToken') ?? 0);
    const to = from + Number(url.searchParams.get('pageSize') ?? 100);
    return json(res, 200, { files: files.slice(from, to), ...(to < files.length ? { nextPageToken: String(to) } : {}) });
  }
  const m = /^\/drive\/v3\/files\/([^/]+)$/.exec(path);
  if (m) {
    const id = decodeURIComponent(m[1]);
    if (appData.has(id) && url.searchParams.get('alt') === 'media') {
      res.writeHead(200, { 'Content-Type': 'application/x-ndjson' });
      return res.end(appData.get(id).body);
    }
    if (url.searchParams.get('alt') === 'media') {
      return setTimeout(() => media(req, res, id), id.startsWith('nml-') ? nmlDelayMs : 0);
    }
    const file = [...COLLECTIONS, ...AUDIO].find((f) => f.id === id);
    if (FOLDERS[id]) return json(res, 200, { id, name: FOLDERS[id] });
    if (file) return json(res, 200, file);
    return json(res, 404, { error: { code: 404, message: 'File not found' } });
  }
  json(res, 404, { error: { code: 404, message: 'not found' } });
}
