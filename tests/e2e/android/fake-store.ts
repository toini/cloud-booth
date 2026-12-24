import { readFileSync } from 'node:fs';
import { createServer, request, type ServerResponse } from 'node:http';
import { fileURLToPath } from 'node:url';
import { CRATE_LISTS, CRATE_RELEASES, DISCOGS } from '../crates-mock';
import { LISTS, RELEASES } from '../discover-mock';

/**
 * Our server with a store behind it that no test may call for real: answers the Discover routes from the web suite's
 * fixtures and passes everything else on. The app's own code makes these requests, not its WebView, so Playwright
 * cannot answer them.
 */
export async function startFakeStore(): Promise<{ port: number; previews: string[]; stop: () => void }> {
  const port = Number(process.env.ANDROID_E2E_STORE_PORT);
  const previews: string[] = [];
  const tone = readFileSync(fileURLToPath(new URL('../fixtures/audio/tone.mp3', import.meta.url)));
  const mp3 = Buffer.concat(Array(6).fill(tone)); // a minute

  const json = (res: ServerResponse, status: number, body: unknown) => {
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(body));
  };
  const server = createServer({ keepAliveTimeout: 240_000 }, (req, res) => {
    const url = new URL(req.url!, 'http://localhost');
    const target = url.searchParams.get('url') ?? '';
    if (url.pathname.startsWith('/api/proxy/discover/')) {
      // The app asks where the store's audio is, and streams it from there.
      previews.push(url.pathname);
      return json(res, 200, { url: `http://${req.headers.host}/store-audio.mp3` });
    }
    if (url.pathname === '/store-audio.mp3') {
      const m = /bytes=(\d+)-(\d*)/.exec(req.headers.range ?? '');
      const start = m ? Number(m[1]) : 0;
      const end = m?.[2] ? Math.min(Number(m[2]), mp3.length - 1) : mp3.length - 1;
      res.writeHead(m ? 206 : 200, {
        'Content-Type': 'audio/mpeg',
        'Accept-Ranges': 'bytes',
        'Content-Length': end - start + 1,
        ...(m ? { 'Content-Range': `bytes ${start}-${end}/${mp3.length}` } : {}),
      });
      return res.end(mp3.subarray(start, end + 1));
    }
    if (url.pathname === '/api/discover/status') return json(res, 200, { bandcamp: { usedToday: 12, dailyCap: 500 } });
    if (url.pathname === '/api/discover/bandcamp/releases') {
      const host = new URL(target).host;
      const crate = CRATE_LISTS[host]?.map((u) => CRATE_RELEASES.find((r) => r.url === u)!);
      const releases = (crate ?? LISTS[host])?.map((r) => ({ url: r.url, type: 'album', id: r.id, title: r.title, artist: r.artist }));
      return releases ? json(res, 200, { source: 'bandcamp', page: `https://${host}/music`, releases }) : json(res, 404, {});
    }
    if (url.pathname === '/api/discover/bandcamp/release') {
      const release = [...Object.values(RELEASES), ...CRATE_RELEASES].find((r) => r.url === target);
      return json(res, release ? 200 : 404, release ?? {});
    }
    if (url.pathname === '/api/discover/discogs/lookup') {
      const [artist, title, release] = ['artist', 'title', 'release'].map((k) => url.searchParams.get(k));
      const none = { artist, title, candidates: [], ambiguous: false, best: null };
      return json(res, 200, DISCOGS[title + (release ? `#${release}` : '')] ?? none);
    }
    if (url.pathname.startsWith('/api/discover/')) return json(res, 404, {});

    const on = request({ port: process.env.ANDROID_E2E_SERVER_PORT, path: req.url, method: req.method, headers: req.headers },
      (answer) => { res.writeHead(answer.statusCode!, answer.headers); answer.pipe(res); });
    on.on('error', () => res.destroy());
    req.pipe(on);
  });
  await new Promise<void>((done) => server.listen(port, done));
  return { port, previews, stop: () => { server.close(); server.closeAllConnections(); } };
}
