// Test the actual archive from an isolated install, rather than source imports.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync } from 'node:child_process';
const root = new URL('../', import.meta.url);
test('versioned npm archive ships a working matched JS/WASM pair', t => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'slick-package-'));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
  // Build first (npm run build), so archive validation can stay deterministic.
  const packed = JSON.parse(execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', temp], {
    cwd: root, encoding: 'utf8',
  }))[0];
  assert.equal(packed.version, '0.2.0');
  for (const name of ['web/slick-patch.js', 'web/slick-patch.d.ts', 'web/patch-worker.js', 'web/worker-client.js',
    'dist/hpatch.wasm', 'dist/release.json', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES']) {
    assert.ok(packed.files.some(file => file.path === name), `missing ${name}`);
  }
  execFileSync('npm', ['install', '--ignore-scripts', '--no-audit', '--no-fund', path.join(temp, packed.filename)], { cwd: temp });
  execFileSync(fileURLToPath(new URL('../.venv/' + (process.platform === 'win32' ? 'Scripts/python.exe' : 'bin/python'), import.meta.url)), ['-c',
    "from slick_patch import make_hdiff; from pathlib import Path; Path('fixture.diff').write_bytes(make_hdiff(b'', b'packaged', 1))"], { cwd: temp });
  const proof = execFileSync(process.execPath, ['--input-type=module', '-e', `
    import { createPatcher } from 'slick-patcher';
    import { applyRouteFileInWorker } from 'slick-patcher/worker';
    import fs from 'node:fs';
    import crypto from 'node:crypto';
    const report = JSON.parse(fs.readFileSync('node_modules/slick-patcher/dist/release.json'));
    for (const [name, entry] of Object.entries(report.artifacts)) {
      const bytes = fs.readFileSync('node_modules/slick-patcher/' + name);
      if (bytes.length !== entry.bytes || crypto.createHash('sha256').update(bytes).digest('hex') !== entry.sha256) throw Error('artifact skew');
    }
    const patcher = await createPatcher();
    const diff = fs.readFileSync(${JSON.stringify(path.join(temp, 'fixture.diff'))});
    const out = patcher.apply(new Uint8Array(), diff, undefined, 8);
    if (new TextDecoder().decode(out) !== 'packaged') throw Error('reconstruction failed');
    if (typeof applyRouteFileInWorker !== 'function') throw Error('worker export missing');
    console.log(report.version);
  `], { cwd: temp, encoding: 'utf8', env: { ...process.env } });
  assert.equal(proof.trim(), '0.2.0');
});
