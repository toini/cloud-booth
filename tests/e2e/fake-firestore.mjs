// A stand-in for Firestore and for Cloud Run's metadata server, where the server keeps each person's Spotify
// connection (ADR 20261222-46, amendment 2026-12-26). Spotify__StoreEndpoint points here, a seam the server
// refuses outside Development. Only what the server uses: read a document, and write one's fields on a condition.
//
// The specs steer it through /__control/*: reset, state, and down?on=1|0.
import { createServer } from 'node:http';

const PORT = Number(process.env.FAKE_FIRESTORE_PORT ?? 5393);
const TOKEN = 'fake-service-account-token';
const DOCUMENTS = /^\/v1\/projects\/[^/]+\/databases\/[^/]+\/documents\/(.+)$/;

const documents = new Map();
let down = false;
let writes = 0;

const json = (res, status, body) => {
  res.writeHead(status, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(body));
};
const refuse = (res, code, status, message) => json(res, code, { error: { code, status, message } });

createServer({ keepAliveTimeout: 240_000 }, async (req, res) => {
  const url = new URL(req.url, `http://localhost:${PORT}`);
  let body = '';
  for await (const chunk of req) body += chunk;

  if (url.pathname.startsWith('/__control/')) {
    switch (url.pathname.slice('/__control/'.length)) {
      case 'reset': documents.clear(); down = false; break;
      case 'down': down = url.searchParams.get('on') === '1'; break;
      case 'state': break;
      default: return json(res, 404, {});
    }
    return json(res, 200, { documents: Object.fromEntries([...documents].map(([k, v]) => [k, v.fields])) });
  }
  if (down) return refuse(res, 503, 'UNAVAILABLE', 'fake outage');
  if (url.pathname === '/computeMetadata/v1/instance/service-accounts/default/token') {
    if (req.headers['metadata-flavor'] !== 'Google') return json(res, 403, {});
    return json(res, 200, { access_token: TOKEN, expires_in: 3600, token_type: 'Bearer' });
  }
  const name = DOCUMENTS.exec(url.pathname)?.[1];
  if (!name) return refuse(res, 404, 'NOT_FOUND', 'no such route');
  if (req.headers.authorization !== `Bearer ${TOKEN}`) return refuse(res, 401, 'UNAUTHENTICATED', 'fake');

  const held = documents.get(name);
  if (req.method === 'PATCH') {
    const at = url.searchParams.get('currentDocument.updateTime');
    if (url.searchParams.get('currentDocument.exists') === 'false' && held) {
      return refuse(res, 409, 'ALREADY_EXISTS', 'Document already exists');
    }
    if (at && !held) return refuse(res, 404, 'NOT_FOUND', 'No document to update');
    if (at && held.updateTime !== at) return refuse(res, 400, 'FAILED_PRECONDITION', 'the stored version differs');
    const updateTime = `2026-12-26T12:00:00.${String(++writes).padStart(6, '0')}Z`;
    // What the mask names is set or deleted, the rest stays.
    const [fields, sent] = [{ ...held?.fields }, JSON.parse(body).fields];
    for (const f of url.searchParams.getAll('updateMask.fieldPaths')) {
      if (f in sent) fields[f] = sent[f]; else delete fields[f];
    }
    documents.set(name, { fields, updateTime });
  }
  const now = documents.get(name);
  if (!now) return refuse(res, 404, 'NOT_FOUND', 'Document not found.');
  json(res, 200, { name, ...now });
}).listen(PORT, () => console.log(`fake Firestore on ${PORT}`));
