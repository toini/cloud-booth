// Stands between the app and our server in the Android tests, as Google's front end does in front of Cloud Run.
// It passes everything on, WebSockets included, except what Google refuses and our server accepts:
//
// - a POST, PUT or PATCH over HTTP/1.1 that does not say how long it is: 411.
//
//   FRONT_PORT=5401 SERVER_PORT=5406 node google-front.mjs

import { createServer, request } from 'node:http';

const FRONT_PORT = Number(process.env.FRONT_PORT ?? 5401);
const SERVER_PORT = Number(process.env.SERVER_PORT ?? 5406);

/** The same request to the server, with the headers as they came (Host too: the server compares Origin with it). */
const passOn = (req) => request({ host: '127.0.0.1', port: SERVER_PORT, method: req.method, path: req.url, headers: req.headers });

/** Google keeps an idle connection open for minutes. Node closes it after 6 s, and a request sent at that moment is lost. */
const KEEP_OPEN = { keepAliveTimeout: 240_000 };

const front = createServer(KEEP_OPEN, (req, res) => {
  const saysItsLength = 'content-length' in req.headers || 'transfer-encoding' in req.headers;
  if (['POST', 'PUT', 'PATCH'].includes(req.method) && !saysItsLength) {
    console.error(`411 ${req.method} ${req.url.split('?')[0]}: no Content-Length`);
    res.writeHead(411, { 'Content-Length': 0 }).end();
    return;
  }
  const onward = passOn(req);
  onward.on('response', (answer) => {
    res.writeHead(answer.statusCode, answer.headers);
    answer.pipe(res);
    answer.on('error', () => res.destroy());
  });
  onward.on('error', () => (res.headersSent ? res.destroy() : res.writeHead(502).end()));
  res.on('close', () => onward.destroy());
  req.pipe(onward);
});

front.on('upgrade', (req, socket, head) => {
  const onward = passOn(req);
  const headOf = (answer) => {
    const lines = [`HTTP/1.1 ${answer.statusCode} ${answer.statusMessage}`];
    for (let i = 0; i < answer.rawHeaders.length; i += 2) lines.push(`${answer.rawHeaders[i]}: ${answer.rawHeaders[i + 1]}`);
    return `${lines.join('\r\n')}\r\n\r\n`;
  };
  onward.on('upgrade', (answer, server, first) => {
    socket.write(headOf(answer));
    socket.write(first);
    server.write(head);
    server.pipe(socket).pipe(server);
    server.on('error', () => socket.destroy());
    socket.on('error', () => server.destroy());
  });
  // Refused: a plain answer, such as 401 for a bad ticket.
  onward.on('response', (answer) => {
    socket.write(headOf(answer));
    answer.pipe(socket);
  });
  onward.on('error', () => socket.destroy());
  socket.on('error', () => onward.destroy());
  onward.end();
});

front.listen(FRONT_PORT, () => console.log(`Google's front end on :${FRONT_PORT}, the server on :${SERVER_PORT}`));
