// End-to-end proof: plan a route with web/route.py, apply every entry
// through slick-patch.js, verify the rebuilt tree. Runs under
// `node --test web/` (bare asserts; any failure fails the file).
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createPatcher, applyRouteFile } from "./slick-patch.js";
import { seededBytes } from "./fixture.mjs";

const ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const work = fs.mkdtempSync(path.join(os.tmpdir(), "slick-e2e-"));
try {
  const oldDir = path.join(work, "old");
  const newDir = path.join(work, "new");
  const routeDir = path.join(work, "route");
  fs.mkdirSync(path.join(oldDir, "data"), { recursive: true });
  fs.mkdirSync(path.join(newDir, "data"), { recursive: true });

  // Identical file (omitted from manifest), edited file, new file,
  // empty file, deleted file.
  const same = seededBytes(21, 300_000);
  fs.writeFileSync(path.join(oldDir, "same.bin"), same);
  fs.writeFileSync(path.join(newDir, "same.bin"), same);
  const oldMovie = seededBytes(22, 1_000_000);
  const newMovie = Buffer.from(oldMovie);
  Buffer.from("e2e-scattered-edit-one").copy(newMovie, 5_000);
  Buffer.from("e2e-scattered-edit-two").copy(newMovie, 900_000);
  fs.writeFileSync(path.join(oldDir, "data", "m.pam"), oldMovie);
  fs.writeFileSync(path.join(newDir, "data", "m.pam"), newMovie);
  const oldChurn = seededBytes(25, 2_000_000);
  const newChurn = Buffer.from(oldChurn);
  for (let i = 0; i < 500; i++) {
    newChurn[i * 4000] ^= 0xff;
  }
  seededBytes(26, 100_000).copy(newChurn, 1_500_000);
  fs.writeFileSync(path.join(oldDir, "data", "churn.pam"), oldChurn);
  fs.writeFileSync(path.join(newDir, "data", "churn.pam"), newChurn);
  fs.writeFileSync(path.join(newDir, "data", "added.pam"),
    seededBytes(23, 50_000));
  fs.writeFileSync(path.join(newDir, "data", "empty.pam"), Buffer.alloc(0));
  fs.writeFileSync(path.join(oldDir, "gone.bin"), seededBytes(24, 10));

  execFileSync(path.join(ROOT, ".venv", process.platform === "win32" ? "Scripts/python.exe" : "bin/python"), [
    path.join(ROOT, "web", "route.py"),
    "--old", oldDir, "--new", newDir, "--out", routeDir,
    "--from", "a", "--to", "b",
  ], { stdio: "pipe" });

  const manifest = JSON.parse(
    fs.readFileSync(path.join(routeDir, "manifest.json"), "utf8"));
  assert.equal(manifest.schema, "slick-hdiff-route/v2");
  assert.equal(manifest.format, "hdiff-sd");
  assert.equal(manifest.files.length, 4); // same.bin omitted
  assert.deepStrictEqual(manifest.deleted, ["gone.bin"]);
  // Copied client files must match the repo's bytes exactly (no skew).
  for (const name of ["slick-patch.js", "hpatch.wasm"]) {
    const shipped = fs.readFileSync(path.join(routeDir, name));
    const src = name.endsWith(".wasm")
      ? path.join(ROOT, "dist", name)
      : path.join(ROOT, "web", name);
    assert.ok(shipped.equals(fs.readFileSync(src)), `${name} skewed`);
    assert.equal(crypto.createHash("sha256").update(shipped).digest("hex"),
      manifest.client[name]);
  }
  // Standalone route bundles must carry project and third-party notices.
  for (const notice of ["LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES"]) {
    const shipped = fs.readFileSync(path.join(routeDir, notice));
    assert.ok(shipped.equals(fs.readFileSync(path.join(ROOT, notice))),
      `${notice} missing or skewed in route bundle`);
  }

  // Standalone route module resolves its adjacent hpatch.wasm without explicit wasmUrl.
  const routeMod = await import(pathToFileURL(path.join(routeDir, "slick-patch.js")).href);
  const patcher = await routeMod.createPatcher();
  const fetchBytes = async (url) =>
    new Uint8Array(fs.readFileSync(url.replace("file://", "")));
  for (const entry of manifest.files) {
    // Old tree is explicit (it is not under the route); diffs ride baseUrl
    // to cover URL joining.
    const out = await applyRouteFile(patcher, entry, {
      fetchBytes,
      baseUrl: `file://${routeDir}`,
      oldUrl: `file://${path.join(oldDir, entry.path)}`,
    });
    const want = fs.readFileSync(path.join(newDir, entry.path));
    assert.ok(Buffer.from(out).equals(want), `bytes differ: ${entry.path}`);
    console.log(`ok: ${entry.path} (${out.length} bytes)`);
  }

  // Sliced route: tiny slices force multi-part diffs; one entry applies
  // through the full stream path (fd-backed old reader, direct writer).
  const slicedDir = path.join(work, "sliced");
  execFileSync(path.join(ROOT, ".venv", process.platform === "win32" ? "Scripts/python.exe" : "bin/python"), [
    path.join(ROOT, "web", "route.py"),
    "--old", oldDir, "--new", newDir, "--out", slicedDir,
    "--from", "a", "--to", "b", "--slice-mb", "0.05",
  ], { stdio: "pipe" });
  const sliced = JSON.parse(
    fs.readFileSync(path.join(slicedDir, "manifest.json"), "utf8"));
  const movie = sliced.files.find((e) => e.path === "data/churn.pam");
  assert.ok(movie.parts.length > 1, "expected multi-part diff");
  for (const part of movie.parts) {
    const data = fs.readFileSync(path.join(slicedDir, part.name));
    assert.equal(data.length, part.bytes);
    assert.equal(crypto.createHash("sha256").update(data).digest("hex"),
      part.sha256);
  }
  const oldMovieP = path.join(oldDir, "data", "churn.pam");
  const fd = fs.openSync(oldMovieP, "r");
  try {
    const size = fs.fstatSync(fd).size;
    const fdReader = {
      size,
      pread: (offset, length) => {
        if (offset + length > size) {
          throw new Error("read out of range");
        }
        const buf = Buffer.alloc(length);
        const got = fs.readSync(fd, buf, 0, length, offset);
        if (got !== length) {
          throw new Error("short read");
        }
        return new Uint8Array(buf.buffer, buf.byteOffset, got);
      },
    };
    const chunks = [];
    const ret = await applyRouteFile(patcher, movie, {
      fetchBytes: async (url) =>
        new Uint8Array(fs.readFileSync(url.replace("file://", ""))),
      baseUrl: `file://${slicedDir}`,
      oldReader: fdReader,
      writer: { write: (c) => chunks.push(Buffer.from(c)) },
    });
    const wantMovie = fs.readFileSync(path.join(newDir, "data", "churn.pam"));
    assert.ok(Buffer.concat(chunks).equals(wantMovie), "sliced bytes differ");
    assert.deepStrictEqual(ret,
      { bytesWritten: wantMovie.length, sha256: movie.to_sha256 });
    console.log(`ok: data/churn.pam streamed (${movie.parts.length} parts)`);
  } finally {
    fs.closeSync(fd);
  }
  console.log("e2e: all route entries rebuilt byte-exact");
} finally {
  fs.rmSync(work, { recursive: true, force: true });
}
