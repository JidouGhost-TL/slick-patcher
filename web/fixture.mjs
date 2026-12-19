// Shared test helpers: seeded bytes keep fixture failures reproducible,
// auto-cleaned tmp dirs keep os.tmpdir tidy.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// Deterministic incompressible-ish bytes (xorshift32). Same seed, same
// bytes, every run — a byte-dependent failure reproduces.
export function seededBytes(seed, n) {
  let s = seed >>> 0 || 1;
  const out = Buffer.alloc(n);
  for (let i = 0; i < n; i++) {
    s ^= s << 13;
    s >>>= 0;
    s ^= s >> 17;
    s ^= s << 5;
    s >>>= 0;
    out[i] = s & 0xff;
  }
  return out;
}

export function mktmp(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}
