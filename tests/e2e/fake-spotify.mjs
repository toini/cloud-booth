// A stand-in for Spotify's sign-in and Web API (ADR 20261222-46), for playwright.spotify.config.ts. The server is
// pointed here with Spotify__AuthorizeEndpoint / __TokenEndpoint / __ApiBase, seams it refuses outside Development.
//
// Every name and id is made up. Spotify's terms forbid putting its content into AI tools, and this repository is
// public: never record a real answer here. The shapes follow the Web API reference as of December 2026.
//
// The specs steer it through /__control/*: reset, state, revoke-all, fail?path=…&status=…&reason=… and heal.
import { createServer } from 'node:http';

const PORT = Number(process.env.FAKE_SPOTIFY_PORT ?? 5392);
const CLIENT = `Basic ${Buffer.from('fake-spotify-client:fake-spotify-secret').toString('base64')}`;

let state;
const reset = () => {
  // Grant numbers never restart: the server keeps access tokens per refresh token.
  const grant = state?.grant ?? 0;
  state = { grant, revokedUpTo: grant, fail: {}, calls: [] };
};
reset();

const web = (kind, id) => ({ spotify: `https://open.spotify.com/${kind}/${id}` });
const song = (n, extra = {}) => ({
  type: 'track', id: `song${n}`, name: `Made-up song ${n}`, uri: `spotify:track:song${n}`, explicit: false,
  artists: [{ name: `Nobody ${n}` }], album: { name: `Imaginary album ${n}` }, duration_ms: 60_000 + n * 1000,
  is_local: false, external_urls: web('track', `song${n}`), ...extra,
});
const entry = (item) => ({ added_at: '2026-12-01T10:00:00Z', is_local: item?.is_local ?? false, item });

const PLAYLISTS = [
  { id: 'warmup1', name: 'Fake warm-up', items: [
    entry(song(1)),
    entry(song(2, { explicit: true })),
    entry(song(3, { is_local: true, name: 'My own rip', external_urls: {} })),
    entry(song(4, { restrictions: { reason: 'market' } })),
    entry(null),
    entry({ type: 'episode', id: 'talk1', name: 'A made-up talk', show: { name: 'Fake show' }, duration_ms: 90_000,
      external_urls: web('episode', 'talk1') }),
  ] },
  { id: 'long1', name: 'Fake long list', items: Array.from({ length: 130 }, (_, i) => entry(song(i + 100))) },
  { id: 'empty1', name: 'Fake empty list', items: [] },
  // Spotify's own playlists are listed, but their items answer 404.
  { id: 'editorial1', name: 'Fake editorial list', items: null },
];
const LIKED = Array.from({ length: 3 }, (_, i) => ({ added_at: '2026-12-01T10:00:00Z', track: song(i + 500) }));

const json = (res, status, body, headers = {}) => {
  res.writeHead(status, { 'Content-Type': 'application/json', ...headers });
  res.end(JSON.stringify(body));
};
const readBody = (req) =>
  new Promise((resolve) => {
    let data = '';
    req.on('data', (c) => { data += c; });
    req.on('end', () => resolve(data));
  });
const page = (url, all, most) => {
  const limit = Math.min(Number(url.searchParams.get('limit') ?? 20), most);
  const offset = Number(url.searchParams.get('offset') ?? 0);
  const end = offset + limit;
  return {
    href: url.href, limit, offset, total: all.length, previous: null, items: all.slice(offset, end),
    next: end < all.length ? `${url.origin}${url.pathname}?offset=${end}&limit=${limit}` : null,
  };
};

/** Google keeps an idle connection open for minutes. Node closes it after 6 s, and a request sent at that moment is lost. */
const KEEP_OPEN = { keepAliveTimeout: 240_000 };

createServer(KEEP_OPEN, async (req, res) => {
  const url = new URL(req.url, `http://localhost:${PORT}`);
  const body = await readBody(req);

  if (url.pathname.startsWith('/__control/')) {
    const q = url.searchParams;
    switch (url.pathname.slice('/__control/'.length)) {
      case 'reset': reset(); break;
      // As when the person removes the app in their Spotify account.
      case 'revoke-all': state.revokedUpTo = state.grant; break;
      case 'fail': state.fail[q.get('path')] = { status: Number(q.get('status')), reason: q.get('reason') }; break;
      case 'heal': state.fail = {}; break;
      case 'state': break;
      default: return json(res, 404, {});
    }
    return json(res, 200, { calls: state.calls });
  }

  // Spotify's consent page: two links, so the browser really leaves and comes back.
  if (url.pathname === '/authorize') {
    const back = new URL(url.searchParams.get('redirect_uri'));
    back.searchParams.set('state', url.searchParams.get('state'));
    const yes = new URL(back);
    yes.searchParams.set('code', 'fake-code');
    const no = new URL(back);
    no.searchParams.set('error', 'access_denied');
    state.calls.push({
      path: '/authorize', scope: url.searchParams.get('scope'), dialog: url.searchParams.get('show_dialog'),
    });
    const esc = (u) => u.href.replaceAll('&', '&amp;');
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(`<h1>Fake Spotify</h1><a href="${esc(yes)}">Agree</a> <a href="${esc(no)}">Cancel</a>`);
    return;
  }

  if (url.pathname === '/token' && req.method === 'POST') {
    const form = Object.fromEntries(new URLSearchParams(body));
    state.calls.push({ path: '/token', grant: form.grant_type });
    if (req.headers.authorization !== CLIENT) return json(res, 400, { error: 'invalid_client' });
    const answer = {
      token_type: 'Bearer', expires_in: 3600, scope: 'playlist-read-private user-library-read',
    };
    if (form.grant_type === 'authorization_code') {
      if (form.code !== 'fake-code') return json(res, 400, { error: 'invalid_grant' });
      state.grant++;
      return json(res, 200, { ...answer, access_token: `at-${state.grant}`, refresh_token: `rt-${state.grant}` });
    }
    const grant = Number(/^rt-(\d+)$/.exec(form.refresh_token ?? '')?.[1] ?? 0);
    if (!grant || grant <= state.revokedUpTo) return json(res, 400, { error: 'invalid_grant' });
    return json(res, 200, { ...answer, access_token: `at-${grant}` });
  }

  if (url.pathname.startsWith('/v1/')) {
    state.calls.push({ path: url.pathname, offset: url.searchParams.get('offset') });
    const grant = Number(/^Bearer at-(\d+)$/.exec(req.headers.authorization ?? '')?.[1] ?? 0);
    if (!grant || grant <= state.revokedUpTo) return json(res, 401, { error: { status: 401, message: 'fake' } });
    const fail = state.fail[url.pathname];
    if (fail) {
      return json(res, fail.status, { reason: fail.reason, error: { status: fail.status } }, { 'Retry-After': '7' });
    }
    if (url.pathname === '/v1/me/playlists') {
      const all = PLAYLISTS.map((p) => ({
        type: 'playlist', id: p.id, name: p.name, owner: { id: 'tester', display_name: 'Fake Tester' },
        external_urls: web('playlist', p.id), items: { total: p.items?.length ?? 0 },
      }));
      return json(res, 200, page(url, all, 50));
    }
    if (url.pathname === '/v1/me/tracks') return json(res, 200, page(url, LIKED, 50));
    const items = PLAYLISTS.find((p) => url.pathname === `/v1/playlists/${p.id}/items`)?.items;
    if (items) return json(res, 200, page(url, items, 100));
  }
  json(res, 404, { error: { status: 404, message: 'fake' } });
}).listen(PORT, () => console.log(`fake Spotify on ${PORT}`));
