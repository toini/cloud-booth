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
//   POST reset        forgets the requests and the delay
//   POST nml-delay?ms=  every collection.nml download waits this long, as a real one of 20 MB does
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const PORT = Number(process.env.FAKE_DRIVE_PORT ?? 5390);
const TOKENS = (process.env.FAKE_DRIVE_TOKEN ?? 'fixture-access-token').split(',');
const SECONDS = Number(process.env.FAKE_DRIVE_WAV_SECONDS ?? 180);
const here = dirname(fileURLToPath(import.meta.url));
const NML = readFileSync(join(here, 'fixtures', 'collection.nml'));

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
/** The recorded set is two hours long, as in the collection. */
const LONG = { 'drive-z11-3': 7200 };

const bodies = new Map();
/** A file's bytes, in the format its name says. */
function audioFor(id) {
  if (!bodies.has(id)) {
    const { name } = AUDIO.find((f) => f.id === id);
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

const json = (res, status, body) => {
  res.writeHead(status, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(body));
};

function list(q) {
  const names = [...q.matchAll(/name = '((?:[^'\\]|\\.)*)'/g)].map((m) => m[1].replace(/\\'/g, "'"));
  if (names.length > 0) return [...COLLECTIONS, ...AUDIO].filter((f) => names.includes(f.name));
  if (q.includes("mimeType contains 'audio/'")) return AUDIO;
  if (q.includes(`mimeType = '${FOLDER_MIME}'`)) {
    return Object.entries(FOLDERS).map(([id, name]) => ({ id, name, mimeType: FOLDER_MIME }));
  }
  return [];
}

function media(req, res, id) {
  const body = id.startsWith('nml-') ? NML : AUDIO.some((f) => f.id === id) ? audioFor(id) : null;
  if (!body) return json(res, 404, { error: { code: 404, message: 'File not found' } });
  const type = [...COLLECTIONS, ...AUDIO].find((f) => f.id === id).mimeType;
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

createServer((req, res) => {
  const url = new URL(req.url, `http://localhost:${PORT}`);
  const path = url.pathname;
  if (path === '/__control/requests') return json(res, 200, requests);
  if (path === '/__control/reset') {
    requests = [];
    nmlDelayMs = 0;
    return json(res, 200, {});
  }
  if (path === '/__control/nml-delay') {
    nmlDelayMs = Number(url.searchParams.get('ms'));
    return json(res, 200, {});
  }
  // Never the Authorization value itself.
  console.log(`${req.method} ${path}${url.search.length > 0 ? ' (query)' : ''} range=${req.headers.range ?? '-'}`);
  if (!TOKENS.some((t) => req.headers.authorization === `Bearer ${t}`)) {
    return json(res, 401, { error: { code: 401, message: 'Invalid Credentials' } });
  }
  if (path === '/drive/v3/about') {
    return json(res, 200, { user: { permissionId: 'toni', emailAddress: 'toni@example.com' } });
  }
  if (path === '/drive/v3/files') return json(res, 200, { files: list(url.searchParams.get('q') ?? '') });
  const m = /^\/drive\/v3\/files\/([^/]+)$/.exec(path);
  if (m) {
    const id = decodeURIComponent(m[1]);
    if (url.searchParams.get('alt') === 'media') {
      return setTimeout(() => media(req, res, id), id.startsWith('nml-') ? nmlDelayMs : 0);
    }
    const file = [...COLLECTIONS, ...AUDIO].find((f) => f.id === id);
    if (FOLDERS[id]) return json(res, 200, { id, name: FOLDERS[id] });
    if (file) return json(res, 200, file);
    return json(res, 404, { error: { code: 404, message: 'File not found' } });
  }
  json(res, 404, { error: { code: 404, message: 'not found' } });
}).listen(PORT, () => console.log(`fake Drive on ${PORT}`));
