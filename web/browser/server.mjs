import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { seededBytes } from '../fixture.mjs';
const root = path.resolve(fileURLToPath(new URL('../../', import.meta.url)));
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'slick-browser-'));
const old = seededBytes(100, 512 * 1024), target = seededBytes(101, 512 * 1024);
fs.writeFileSync(path.join(temp, 'old'), old); fs.writeFileSync(path.join(temp, 'new'), target);
execFileSync(path.join(root, 'third_party/hdiff/hdiffz'), ['-m', '-SD', '-c-zstd-1',
  path.join(temp, 'old'), path.join(temp, 'new'), path.join(temp, 'diff')]);
const diff = fs.readFileSync(path.join(temp, 'diff'));
const sha = bytes => crypto.createHash('sha256').update(bytes).digest('hex');
const assets = new Map([['/fixtures/old', old], ['/fixtures/new', target], ['/fixtures/diff', diff]]);
const parts = [];
for (let off = 0, i = 0; off < diff.length; off += 64 * 1024, i++) {
  const bytes = diff.subarray(off, off + 64 * 1024), name = `part${i}`;
  assets.set(`/fixtures/${name}`, bytes);
  parts.push({ name, bytes: bytes.length, sha256: sha(bytes) });
}
assets.set('/fixtures/entry.json', Buffer.from(JSON.stringify({ path: 'old', from_bytes: old.length,
  from_sha256: sha(old), to_sha256: sha(target), output_bytes: target.length, parts })));
const server = http.createServer((req, res) => {
  const name = new URL(req.url, 'http://localhost').pathname;
  let bytes = assets.get(name);
  if (name === '/') { res.setHeader('Content-Type', 'text/html'); res.end('<!doctype html><title>Slick browser tests</title>'); return; }
  if (!bytes) {
    const file = path.resolve(root, '.' + name);
    if (!file.startsWith(root + path.sep) || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
      res.writeHead(404); res.end(); return;
    }
    bytes = fs.readFileSync(file);
  }
  const type = name.endsWith('.wasm') ? 'application/wasm' : /\.(m?js)$/.test(name) ? 'text/javascript'
    : name.endsWith('.json') ? 'application/json' : 'application/octet-stream';
  res.setHeader('Content-Type', type); res.end(bytes);
});
server.listen(4173, '127.0.0.1');
const cleanup = () => { fs.rmSync(temp, { recursive: true, force: true }); server.close(() => process.exit()); };
process.on('SIGTERM', cleanup); process.on('SIGINT', cleanup);
