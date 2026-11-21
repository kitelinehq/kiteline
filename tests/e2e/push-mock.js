// A stand-in browser push service for tests/e2e/push.sh (Node only, no packages, 127.0.0.1 only).
// It plays the phone's side too: it makes the subscription keys, decrypts each message (RFC 8291 aes128gcm)
// and checks the VAPID JWT (RFC 8292, ES256 over the server's public key).
//
//   node push-mock.js <dir>
// writes <dir>/port and <dir>/sub.json (the PushSubscription JSON to PUT), then for every POST to /push/*
// appends one JSON line to <dir>/got.jsonl. It answers with the status in <dir>/status (default 201).
// <dir>/vapid.txt, when present, is the public key the JWT must verify with.
'use strict';
const http = require('node:http');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const dir = process.argv[2];
const b64 = b => Buffer.from(b).toString('base64url');
const ua = crypto.createECDH('prime256v1');
ua.generateKeys();
const auth = crypto.randomBytes(16);

function decrypt(body) {
  const salt = body.subarray(0, 16);
  const rs = body.readUInt32BE(16);
  const idlen = body[20];
  const sender = body.subarray(21, 21 + idlen);
  const sealed = body.subarray(21 + idlen);
  const shared = ua.computeSecret(sender);
  const info = Buffer.concat([Buffer.from('WebPush: info\0'), ua.getPublicKey(), sender]);
  const ikm = Buffer.from(crypto.hkdfSync('sha256', shared, auth, info, 32));
  const cek = Buffer.from(crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: aes128gcm\0'), 16));
  const nonce = Buffer.from(crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: nonce\0'), 12));
  const d = crypto.createDecipheriv('aes-128-gcm', cek, nonce);
  d.setAuthTag(sealed.subarray(sealed.length - 16));
  const plain = Buffer.concat([d.update(sealed.subarray(0, sealed.length - 16)), d.final()]);
  let end = plain.length - 1;
  while (end >= 0 && plain[end] === 0) end--;
  if (plain[end] !== 2) throw new Error('no last-record delimiter');
  return { rs, idlen, headerLen: 21 + idlen, paddedLen: plain.length, payload: JSON.parse(plain.subarray(0, end).toString('utf8')) };
}

function verifyJwt(authz) {
  const m = /^vapid t=([\w-]+\.[\w-]+\.[\w-]+), k=([\w-]+)$/.exec(authz || '');
  if (!m) return { valid: false, error: `bad Authorization header: ${authz}` };
  const [header, claims, sig] = m[1].split('.');
  const k = Buffer.from(m[2], 'base64url');
  const key = crypto.createPublicKey({ key: { kty: 'EC', crv: 'P-256', x: b64(k.subarray(1, 33)), y: b64(k.subarray(33, 65)) }, format: 'jwk' });
  const valid = crypto.verify('sha256', Buffer.from(`${header}.${claims}`), { key, dsaEncoding: 'ieee-p1363' }, Buffer.from(sig, 'base64url'));
  let expected = null;
  try { expected = fs.readFileSync(path.join(dir, 'vapid.txt'), 'utf8').trim(); } catch { /* not given */ }
  return {
    valid, k: m[2], keyMatches: expected === null ? null : expected === m[2],
    header: JSON.parse(Buffer.from(header, 'base64url')), ...JSON.parse(Buffer.from(claims, 'base64url')),
  };
}

const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', c => chunks.push(c));
  req.on('end', () => {
    let status = 201;
    try { status = Number(fs.readFileSync(path.join(dir, 'status'), 'utf8').trim()) || 201; } catch { /* default */ }
    const rec = {
      at: Date.now(), method: req.method, path: req.url, answered: status,
      headers: { ttl: req.headers.ttl, urgency: req.headers.urgency, topic: req.headers.topic, contentEncoding: req.headers['content-encoding'] },
    };
    try {
      rec.jwt = verifyJwt(req.headers.authorization);
      Object.assign(rec, decrypt(Buffer.concat(chunks)));
    } catch (e) { rec.error = String(e); }
    fs.appendFileSync(path.join(dir, 'got.jsonl'), JSON.stringify(rec) + '\n');
    res.writeHead(status).end();
  });
});
server.listen(0, '127.0.0.1', () => {
  const port = server.address().port;
  fs.writeFileSync(path.join(dir, 'sub.json'), JSON.stringify({
    endpoint: `http://127.0.0.1:${port}/push/phone-1`, keys: { p256dh: b64(ua.getPublicKey()), auth: b64(auth) },
  }));
  fs.writeFileSync(path.join(dir, 'port'), String(port));
});
