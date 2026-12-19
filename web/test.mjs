// Node smoke test for slick-patch.js + dist/hpatch.wasm. No framework:
// run `node --test web/` from the repo root (with e2e.test.mjs).
// Fixtures generate on the fly with the vendored hdiffz (run
// third_party/build.sh and web/hpatch/build.sh first).
import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import {
  createPatcher, applyRouteFile, memoryReader, partsReader, blobReader,
  opfsReader, collectWriter, createSha256, spillPartsToOpfs,
  STREAM_HASH_THRESHOLD, applyRouteFileToWritable,
} from "./slick-patch.js";
import { fakeOpfs } from "./opfs-fixture.mjs";
import { seededBytes, mktmp } from "./fixture.mjs";

const ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const WASM = path.join(ROOT, "dist", "hpatch.wasm");
const HDIFFZ = path.join(ROOT, "third_party", "hdiff", "hdiffz");
const HPATCHZ = path.join(ROOT, "third_party", "hdiff", "hpatchz");

function needTools() {
  for (const p of [WASM, HDIFFZ, HPATCHZ]) {
    assert.ok(fs.existsSync(p), `missing ${p}: run the build scripts first`);
  }
}

const sha = (b) => crypto.createHash("sha256").update(b).digest("hex");

const SD_FLAGS = ["-m", "-SD", "-c-zstd-1"];
const CLASSIC_FLAGS = ["-m", "-c-zstd-1"];

function fixture(dir, name, oldB, newB, flags = SD_FLAGS) {
  const oldP = path.join(dir, `${name}.old`);
  const newP = path.join(dir, `${name}.new`);
  const diffP = path.join(dir, `${name}.hdiff`);
  fs.writeFileSync(oldP, oldB);
  fs.writeFileSync(newP, newB);
  execFileSync(HDIFFZ, [...flags, oldP, newP, diffP], { stdio: "pipe" });
  const diffB = fs.readFileSync(diffP);
  return {
    entry: {
      path: name,
      from_sha256: sha(oldB),
      to_sha256: sha(newB),
      output_bytes: newB.length,
      parts: [{
        name: `${name}.hdiff`,
        bytes: diffB.length,
        sha256: sha(diffB),
      }],
    },
    oldB,
    newB,
    diffB,
  };
}

function edited(seed, size, edits) {
  const oldB = seededBytes(seed, size);
  const newB = Buffer.from(oldB);
  for (const [at, text] of edits) {
    Buffer.from(text).copy(newB, at);
  }
  return [oldB, newB];
}

async function patcher() {
  return createPatcher({ wasmBytes: fs.readFileSync(WASM) });
}

test("raw apply round-trips bytes", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(1, 200_000, [
    [1000, "HELLO-PATCH-WORLD"],
    [150_000, "second-edit-here"],
  ]);
  const { diffB } = fixture(dir, "tiny", oldB, newB);
  const p = await patcher();
  const stages = [];
  const out = p.apply(oldB, diffB, (s) => stages.push(s));
  assert.ok(Buffer.from(out).equals(newB));
  assert.deepStrictEqual(stages, ["reset", "size", "apply"]);
});

test("applyRouteFile verifies every stage", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(2, 500_000, [[42, "route-entry-edit"]]);
  const { entry, diffB } = fixture(dir, "file", oldB, newB);
  const byUrl = new Map([
    [`file://${dir}/file`, oldB],
    [`file://${dir}/file.hdiff`, diffB],
  ]);
  const p = await patcher();
  const stages = [];
  const out = await applyRouteFile(p, entry, {
    baseUrl: `file://${dir}/`,
    fetchBytes: async (url) => {
      assert.ok(byUrl.has(url), `unexpected fetch ${url}`);
      return byUrl.get(url);
    },
    onStage: (s) => stages.push(s),
  });
  assert.ok(Buffer.from(out).equals(newB));
  assert.deepStrictEqual(stages, [
    "fetch-old",
    "verify-old",
    "fetch-diff",
    "reset",
    "size",
    "apply",
    "verify-new",
  ]);
});

test("baseUrl joins without a trailing slash", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(3, 100_000, [[7, "join"]]);
  const { entry, diffB } = fixture(dir, "join", oldB, newB);
  const seen = [];
  const p = await patcher();
  const out = await applyRouteFile(p, entry, {
    baseUrl: `file://${dir}`, // no trailing slash
    fetchBytes: async (url) => {
      seen.push(url);
      return url.endsWith(".hdiff") ? diffB : oldB;
    },
  });
  assert.ok(Buffer.from(out).equals(newB));
  assert.deepStrictEqual(seen, [
    `file://${dir}/join`,
    `file://${dir}/join.hdiff`,
  ]);
});

test("new file applies against an empty base", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const newB = seededBytes(4, 120_000);
  const newP = path.join(dir, "added.new");
  const diffP = path.join(dir, "added.hdiff");
  fs.writeFileSync(newP, newB);
  execFileSync(HDIFFZ, [...SD_FLAGS, "", newP, diffP], { stdio: "pipe" });
  const diffB = fs.readFileSync(diffP);
  const entry = {
    path: "added",
    from_sha256: null,
    to_sha256: sha(newB),
    output_bytes: newB.length,
    parts: [{ name: "added.hdiff", bytes: diffB.length, sha256: sha(diffB) }],
  };
  const p = await patcher();
  let fetchedOld = false;
  const out = await applyRouteFile(p, entry, {
    fetchBytes: async (url) => {
      if (!url.endsWith(".hdiff")) {
        fetchedOld = true;
      }
      return diffB;
    },
  });
  assert.ok(Buffer.from(out).equals(newB));
  assert.equal(fetchedOld, false);
});

test("empty file applies to empty output", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const newB = Buffer.alloc(0);
  const newP = path.join(dir, "empty.new");
  const diffP = path.join(dir, "empty.hdiff");
  fs.writeFileSync(newP, newB);
  execFileSync(HDIFFZ, [...SD_FLAGS, "", newP, diffP], { stdio: "pipe" });
  const diffB = fs.readFileSync(diffP);
  assert.ok(diffB.length > 0); // hdiffz emits a real (tiny) diff
  const entry = {
    path: "empty",
    from_sha256: null,
    to_sha256: sha(newB),
    output_bytes: 0,
    parts: [{ name: "empty.hdiff", bytes: diffB.length, sha256: sha(diffB) }],
  };
  const p = await patcher();
  const out = await applyRouteFile(p, entry, {
    fetchBytes: async () => diffB,
  });
  assert.equal(out.length, 0);
  // Raw layer too: 0 is a size, not an error.
  const raw = p.apply(new Uint8Array(0), diffB);
  assert.equal(raw.length, 0);
});

test("reentrant apply is refused, outer survives", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(5, 100_000, [[9, "reenter"]]);
  const { diffB } = fixture(dir, "re", oldB, newB);
  const p = await patcher();
  let innerError = null;
  const out = p.apply(oldB, diffB, (stage) => {
    if (stage === "size") {
      try {
        p.apply(oldB, diffB);
      } catch (e) {
        innerError = e;
      }
    }
  });
  assert.match(innerError?.message || "", /reentrant/);
  assert.ok(Buffer.from(out).equals(newB));
});

test("wrong base fails before patching", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(6, 100_000, [[7, "x"]]);
  const { entry, diffB } = fixture(dir, "base", oldB, newB);
  const p = await patcher();
  await assert.rejects(
    applyRouteFile(p, entry, {
      fetchBytes: async (url) =>
        url.endsWith(".hdiff") ? diffB : seededBytes(7, 100_000),
    }),
    /base file sha mismatch/
  );
});

test("corrupt diff fails loudly", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(8, 100_000, [[7, "x"]]);
  const { entry, diffB } = fixture(dir, "corrupt", oldB, newB);
  const bad = Buffer.from(diffB);
  bad[bad.length - 1] ^= 0xff;
  const p = await patcher();
  // The wrapper's own sha check catches it first.
  await assert.rejects(
    applyRouteFile(p, entry, {
      fetchBytes: async (url) => (url.endsWith(".hdiff") ? bad : oldB),
    }),
    /diff sha mismatch/
  );
  // And the raw layer refuses garbage even without the wrapper.
  assert.throws(
    () => p.apply(oldB, Buffer.from("not-a-diff")),
    /not a readable hdiff patch/
  );
});

test("output tamper fails loudly", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(9, 100_000, [[11, "tamper"]]);
  const { entry, diffB } = fixture(dir, "tamper", oldB, newB);
  const p = await patcher();
  const fetch = async (url) => (url.endsWith(".hdiff") ? diffB : oldB);
  await assert.rejects(
    applyRouteFile(p, { ...entry, output_bytes: entry.output_bytes + 1 },
      { fetchBytes: fetch }),
    /output size (mismatch|differs)/
  );
  const badSha = entry.to_sha256.slice(0, -1) +
    (entry.to_sha256.endsWith("0") ? "1" : "0");
  await assert.rejects(
    applyRouteFile(p, { ...entry, to_sha256: badSha },
      { fetchBytes: fetch }),
    /output sha mismatch/
  );
  const bigPart = {
    ...entry.parts[0],
    bytes: entry.parts[0].bytes + 1,
  };
  await assert.rejects(
    applyRouteFile(p, { ...entry, parts: [bigPart] },
      { fetchBytes: fetch }),
    /diff size mismatch/
  );
});

test("fetch rejection propagates", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(10, 50_000, [[3, "fetch"]]);
  const { entry } = fixture(dir, "fetch", oldB, newB);
  const p = await patcher();
  await assert.rejects(
    applyRouteFile(p, entry, {
      fetchBytes: async () => {
        throw new Error("boom-404");
      },
    }),
    /boom-404/
  );
});

test("malformed entries fail with schema errors", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(11, 50_000, [[3, "schema"]]);
  const { entry, diffB } = fixture(dir, "schema", oldB, newB);
  const p = await patcher();
  const fetch = async (url) => (url.endsWith(".hdiff") ? diffB : oldB);
  const { parts, ...noParts } = entry;
  await assert.rejects(applyRouteFile(p, noParts, { fetchBytes: fetch }),
    /lacks required field: parts/);
  const { from_sha256, ...noBase } = entry;
  await assert.rejects(applyRouteFile(p, noBase, { fetchBytes: fetch }),
    /lacks required field: from_sha256/);
  await assert.rejects(
    applyRouteFile(p, { ...entry, output_bytes: "big" },
      { fetchBytes: fetch }),
    /bad output_bytes/);
  await assert.rejects(
    applyRouteFile(p, { ...entry, parts: [] }, { fetchBytes: fetch }),
    /non-empty parts list/);
  await assert.rejects(
    applyRouteFile(p,
      { ...entry, parts: [{ ...entry.parts[0], bytes: -1 }] },
      { fetchBytes: fetch }),
    /bad bytes/);
});

test("createPatcher loads its packaged WASM by default", async () => {
  needTools();
  assert.equal(typeof (await createPatcher()).apply, "function");
});

test("streaming sha256 matches node:crypto", () => {
  // NIST vectors first, then random cross-checks at padding boundaries.
  const vectors = [
    ["", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"],
    ["abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"],
  ];
  for (const [text, want] of vectors) {
    const h = createSha256();
    h.update(Buffer.from(text));
    assert.equal(h.hex(), want);
  }
  const million = Buffer.alloc(1_000_000, 0x61);
  const hm = createSha256();
  hm.update(million);
  assert.equal(hm.hex(),
    "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
  for (const len of [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128,
                     1000, 100_000]) {
    const data = seededBytes(1000 + len, len);
    const want = sha(data);
    const whole = createSha256();
    whole.update(data);
    assert.equal(whole.hex(), want, `whole len=${len}`);
    // Odd chunk splits must not matter.
    const split = createSha256();
    for (let off = 0; off < data.length;) {
      const step = (off % 3) + 1;
      split.update(data.subarray(off, off + step));
      off += step;
    }
    assert.equal(split.hex(), want, `split len=${len}`);
  }
  // hex() is idempotent and non-mutating.
  const h = createSha256();
  h.update(Buffer.from("ab"));
  assert.equal(h.hex(), h.hex());
  h.update(Buffer.from("c"));
  assert.equal(h.hex(), sha(Buffer.from("abc")));
});

test("wasm streaming hash matches node:crypto", async () => {
  needTools();
  const p = await patcher();
  for (const [text, want] of [
    ["", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"],
    ["abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"],
  ]) {
    const h = p.createStreamingHash();
    h.update(Buffer.from(text));
    assert.equal(h.hex(), want);
  }
  for (const len of [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128,
                     1000, 100_000, 2_500_000]) {
    const data = seededBytes(2000 + len, len);
    const h = p.createStreamingHash();
    // Odd splits, spanning the 1 MB scratch.
    for (let off = 0; off < data.length;) {
      const step = (off % 700_000) + 1;
      h.update(data.subarray(off, off + step));
      off += step;
    }
    assert.equal(h.hex(), sha(data), `len=${len}`);
  }
});

test("wasm hash misuse fails loudly", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(70, 100_000, [[7, "hashguard"]]);
  const { diffB } = fixture(dir, "hg", oldB, newB);
  const p = await patcher();
  // Interleaved hashes: the second retires the first.
  const a = p.createStreamingHash();
  a.update(Buffer.from("a"));
  const b = p.createStreamingHash();
  b.update(Buffer.from("b"));
  assert.equal(b.hex(), sha(Buffer.from("b")));
  assert.throws(() => a.update(Buffer.from("a")), /interleaved/);
  assert.throws(() => a.hex(), /interleaved/);
  // Finished hashes stay finished.
  const c = p.createStreamingHash();
  c.update(Buffer.from("c"));
  assert.equal(c.hex(), sha(Buffer.from("c")));
  assert.throws(() => c.hex(), /already finished/);
  assert.throws(() => c.update(Buffer.from("c")), /already finished/);
  // A pool reset invalidates an unfinished hash's scratch.
  const d = p.createStreamingHash();
  d.update(seededBytes(71, 100));
  p.apply(oldB, diffB); // resets the pool
  assert.throws(() => d.update(seededBytes(72, 100)), /invalidated/);
  assert.throws(() => d.hex(), /invalidated/);
});

test("readers serve exact slices", () => {
  const data = seededBytes(31, 10_000);
  const mem = memoryReader(data);
  assert.equal(mem.size, 10_000);
  assert.ok(Buffer.from(mem.pread(0, 10_000)).equals(data));
  assert.ok(Buffer.from(mem.pread(9999, 1)).equals(data.subarray(9999)));
  assert.throws(() => mem.pread(0, 10_001), /out of range/);
  assert.throws(() => mem.pread(10_000, 1), /out of range/);
  assert.throws(() => mem.pread(-1, 1), /out of range/);

  const parts = partsReader([
    data.subarray(0, 3000), data.subarray(3000, 3001),
    data.subarray(3001),
  ]);
  assert.equal(parts.size, 10_000);
  // Cross-boundary reads assemble without gaps.
  assert.ok(Buffer.from(parts.pread(2999, 3)).equals(data.subarray(2999, 3002)));
  assert.ok(Buffer.from(parts.pread(0, 10_000)).equals(data));
  assert.ok(Buffer.from(parts.pread(3001, 0)).length === 0);
  assert.throws(() => parts.pread(9999, 2), /out of range/);

  // blobReader is worker-only: node has no FileReaderSync.
  assert.throws(() => blobReader(new Blob([data])), /needs a Worker/);

  // A fake sync handle exercises the OPFS reader in node.
  const handle = {
    getSize: () => data.length,
    read: (buf, { at }) => {
      const slice = data.subarray(at, at + buf.length);
      buf.set(slice);
      return slice.length;
    },
  };
  const opfs = opfsReader(handle);
  assert.equal(opfs.size, 10_000);
  assert.ok(Buffer.from(opfs.pread(1234, 5678)).equals(
    data.subarray(1234, 1234 + 5678)));
  assert.throws(() => opfsReader({}), /SyncAccessHandle/);

  const w = collectWriter();
  w.write(data.subarray(0, 4000));
  w.write(data.subarray(4000));
  assert.ok(Buffer.from(w.result()).equals(data));
});

test("collectWriter preallocates when sized", () => {
  const data = seededBytes(32, 10_000);
  // Sized: one buffer, exact peak, overflow refused.
  const sized = collectWriter(10_000);
  sized.write(data.subarray(0, 4000));
  sized.write(data.subarray(4000));
  const once = sized.result();
  assert.ok(Buffer.from(once).equals(data));
  assert.equal(once.buffer.byteLength, 10_000);
  assert.ok(Buffer.from(sized.result()).equals(data)); // re-call is free
  assert.throws(() => sized.write(new Uint8Array(1)), /overflow/);
  assert.throws(() => collectWriter(-1), /non-negative integer/);
  assert.throws(() => collectWriter(1.5), /non-negative integer/);
  // Un-sized: cached join, invalidated by later writes.
  const loose = collectWriter();
  loose.write(data.subarray(0, 5000));
  assert.ok(Buffer.from(loose.result()).equals(data.subarray(0, 5000)));
  loose.write(data.subarray(5000));
  assert.ok(Buffer.from(loose.result()).equals(data));
});

test("classic diffs still apply in memory", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(12, 200_000, [[500, "classic-lives"]]);
  const { diffB } = fixture(dir, "classic", oldB, newB, CLASSIC_FLAGS);
  const p = await patcher();
  assert.ok(Buffer.from(p.apply(oldB, diffB)).equals(newB));
});

test("applyStream round-trips both formats", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const p = await patcher();
  for (const [i, flags] of [SD_FLAGS, CLASSIC_FLAGS].entries()) {
    const [oldB, newB] = edited(20 + i, 300_000, [[999, `stream-${i}`]]);
    const { diffB } = fixture(dir, `s${i}`, oldB, newB, flags);
    const stages = [];
    const w = collectWriter();
    const { bytesWritten, outSha256 } = await p.applyStream({
      old: memoryReader(oldB),
      diff: memoryReader(diffB),
      writer: w,
      newSize: newB.length,
      onStage: (s) => stages.push(s),
    });
    assert.equal(bytesWritten, newB.length);
    assert.equal(outSha256, sha(newB));
    assert.ok(Buffer.from(w.result()).equals(newB));
    assert.deepStrictEqual(stages, ["reset", "apply"]);
  }
});

test("applyStream hashes into direct writers", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(30, 150_000, [[11, "direct"]]);
  const { diffB } = fixture(dir, "direct", oldB, newB);
  const p = await patcher();
  // No result(): the incremental hasher rides the writes.
  const chunks = [];
  const { bytesWritten, outSha256 } = await p.applyStream({
    old: partsReader([oldB]),
    diff: partsReader([diffB.subarray(0, 1000), diffB.subarray(1000)]),
    writer: { write: (c) => chunks.push(Buffer.from(c)) },
    newSize: newB.length,
  });
  assert.equal(bytesWritten, newB.length);
  assert.equal(outSha256, sha(newB));
  assert.ok(Buffer.concat(chunks).equals(newB));
});

test("applyStream refuses bad inputs", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(40, 100_000, [[7, "bad"]]);
  const { diffB } = fixture(dir, "bad", oldB, newB);
  const p = await patcher();
  const good = () => ({
    old: memoryReader(oldB),
    diff: memoryReader(diffB),
    writer: collectWriter(),
    newSize: newB.length,
  });
  // A corrupt-but-wellformed diff can still decode (native hpatchz
  // accepts it too: the format carries no checksum), so corrupt the
  // magic, which no decoder reads past.
  const badDiff = Buffer.from(diffB);
  badDiff[0] ^= 0xff;
  await assert.rejects(
    p.applyStream({ ...good(), diff: memoryReader(badDiff) }),
    /stream patch failed/);
  // Mid-stream corruption in a COMPRESSED diff breaks the zstd frame
  // and the decoder refuses it.
  const [oldBig, newBig] = edited(41, 2_000_000, [
    [100, "compressed-corrupt-a"], [1_900_000, "compressed-corrupt-b"],
  ]);
  const big = fixture(dir, "bigbad", oldBig, newBig);
  const badMid = Buffer.from(big.diffB);
  badMid[Math.floor(badMid.length / 2)] ^= 0xff;
  await assert.rejects(
    p.applyStream({
      old: memoryReader(oldBig),
      diff: memoryReader(badMid),
      writer: collectWriter(),
      newSize: newBig.length,
    }),
    /stream patch failed/);
  await assert.rejects(
    p.applyStream({ ...good(), newSize: newB.length + 1 }),
    /stream patch failed/);
  const short = {
    size: oldB.length,
    pread: () => { throw new Error("boom-short"); },
  };
  await assert.rejects(p.applyStream({ ...good(), old: short }),
    /stream patch failed/);
  await assert.rejects(
    p.applyStream({ ...good(), old: { size: 1 } }),
    /must be a Reader/);
});

test("huge outputs fail early with a stream hint", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB] = edited(50, 1000, []);
  const p = await patcher();
  // hpatch varint: 7-bit groups, high bit set except on the last.
  const pack = (v) => {
    const groups = [];
    do {
      groups.unshift(v % 128);
      v = Math.floor(v / 128);
    } while (v > 0);
    for (let i = 0; i + 1 < groups.length; i++) {
      groups[i] |= 0x80;
    }
    return groups;
  };
  const threeGB = 3 * 1024 * 1024 * 1024;
  const classic = Buffer.from([
    ...Buffer.from("HDIFF13&zstd\0"),
    ...pack(threeGB), // newDataSize past the 2 GiB mem path
    ...pack(0), ...pack(0), ...pack(0), ...pack(0), ...pack(0),
    ...pack(0), ...pack(0), ...pack(0), ...pack(0), ...pack(0),
  ]);
  assert.throws(() => p.apply(oldB, classic), /use applyStream/);
  const sd = Buffer.from([
    ...Buffer.from("HDIFFSF20&zstd\0"),
    ...pack(threeGB), // newDataSize
    ...pack(0), ...pack(0), ...pack(0), ...pack(0), ...pack(0),
  ]);
  assert.throws(() => p.apply(oldB, sd), /use applyStream/);
});

test("route file streams with readers and writers", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(60, 400_000, [[31337, "routed-stream"]]);
  const { entry, diffB } = fixture(dir, "rs", oldB, newB);
  // Split the single part in two to exercise multi-part fetch.
  const mid = Math.floor(diffB.length / 2);
  const halves = [diffB.subarray(0, mid), diffB.subarray(mid)];
  const streamed = {
    ...entry,
    parts: halves.map((h, i) => ({
      name: `rs.hdiff.part${i}`,
      bytes: h.length,
      sha256: sha(h),
    })),
  };
  const p = await patcher();
  const chunks = [];
  const stages = [];
  const ret = await applyRouteFile(p, streamed, {
    fetchBytes: async (url) => halves[Number(url.endsWith("part1"))],
    // partsReader has no .bytes: forces the old verify pre-pass.
    oldReader: partsReader([oldB.subarray(0, 100_000), oldB.subarray(100_000)]),
    writer: { write: (c) => chunks.push(Buffer.from(c)) },
    onStage: (s) => stages.push(s),
  });
  assert.ok(Buffer.concat(chunks).equals(newB));
  assert.deepStrictEqual(ret, { bytesWritten: newB.length, sha256: sha(newB) });
  assert.deepStrictEqual(stages, [
    "verify-old", "fetch-diff", "reset", "apply", "verify-new",
  ]);
});

test("route file collects streamed output by default", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(61, 120_000, [[5, "collect"]]);
  const { entry, diffB } = fixture(dir, "sc", oldB, newB);
  const p = await patcher();
  const out = await applyRouteFile(p, entry, {
    fetchBytes: async (url) => (url.endsWith(".hdiff") ? diffB : oldB),
    stream: true, // forced: identical bytes to the mem path
  });
  assert.ok(out instanceof Uint8Array);
  assert.ok(Buffer.from(out).equals(newB));
});

test("v1 entries fail with an upgrade error", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(62, 50_000, [[3, "v1"]]);
  const { diffB } = fixture(dir, "v1", oldB, newB);
  const p = await patcher();
  const v1 = {
    path: "v1",
    from_sha256: sha(oldB),
    to_sha256: sha(newB),
    output_bytes: newB.length,
    patch: "v1.hdiff",
    patch_sha256: sha(diffB),
    patch_bytes: diffB.length,
  };
  await assert.rejects(
    applyRouteFile(p, v1, { fetchBytes: async () => diffB }),
    /v1 single-patch layout/);
});

test("unsafe locators are refused", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(63, 50_000, [[3, "loc"]]);
  const { entry, diffB } = fixture(dir, "loc", oldB, newB);
  const p = await patcher();
  const fetch = async (url) => (url.endsWith(".hdiff") ? diffB : oldB);
  for (const bad of ["../x", "/abs", "C:/win", "C:\\win", "a\\b", "",
                     ".", "a/", "a/../b"]) {
    await assert.rejects(applyRouteFile(p, { ...entry, path: bad }, {
      fetchBytes: fetch,
    }), /unsafe manifest path/, bad);
  }
  for (const bad of ["a//b", "a/./b", "./a"]) {
    await assert.rejects(applyRouteFile(p, { ...entry, path: bad }, {
      fetchBytes: fetch,
    }), /empty or dot segment/, bad);
  }
  await assert.rejects(applyRouteFile(p, {
    ...entry,
    parts: [{ ...entry.parts[0], name: "../evil" }],
  }, { fetchBytes: fetch }), /unsafe manifest part/);
});


function splitEntry(entry, diffB, n) {
  const size = Math.ceil(diffB.length / n);
  const parts = [];
  for (let i = 0, off = 0; off < diffB.length; i++, off += size) {
    const chunk = diffB.subarray(off, off + size);
    parts.push({
      name: `${entry.parts[0].name}.part${i}`,
      bytes: chunk.length,
      sha256: sha(chunk),
    });
  }
  return { ...entry, parts };
}

test("spillPartsToOpfs caches verified parts on disk", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(80, 200_000, [[1234, "spill"]]);
  const { entry, diffB } = fixture(dir, "spill", oldB, newB);
  const multi = splitEntry(entry, diffB, 3);
  const byName = new Map();
  {
    let off = 0;
    for (const part of multi.parts) {
      byName.set(part.name, diffB.subarray(off, off + part.bytes));
      off += part.bytes;
    }
  }
  const fetch = async (url) => byName.get(url);
  const opfsDir = fakeOpfs();
  const reader = await spillPartsToOpfs(opfsDir, "spill.hdiff", multi.parts,
    fetch);
  assert.equal(reader.size, diffB.length);
  assert.ok(Buffer.from(reader.pread(0, reader.size)).equals(diffB));
  // Cross-part-boundary read through the spilled file.
  const mid = multi.parts[0].bytes;
  assert.ok(Buffer.from(reader.pread(mid - 7, 14)).equals(
    diffB.subarray(mid - 7, mid + 7)));
  // Corrupt fetches fail before any reader exists.
  await assert.rejects(
    spillPartsToOpfs(opfsDir, "short.hdiff", multi.parts,
      async () => Buffer.alloc(10), "", { resume: false }),
    /diff size mismatch/);
  const tampered = new Map(byName);
  const first = multi.parts[0].name;
  const bad = Buffer.from(tampered.get(first));
  bad[0] ^= 0xff;
  tampered.set(first, bad);
  await assert.rejects(
    spillPartsToOpfs(opfsDir, "bad.hdiff", multi.parts,
      async (url) => tampered.get(url), "", { resume: false }),
    /diff sha mismatch/);
  await assert.rejects(
    spillPartsToOpfs({}, "x", multi.parts, fetch), /directory handle/);
  await assert.rejects(
    spillPartsToOpfs(opfsDir, "../x", multi.parts, fetch), /unsafe manifest/);
});

test("route file accepts a verified diffReader", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(81, 200_000, [[777, "diffreader"]]);
  const { entry, diffB } = fixture(dir, "dr", oldB, newB);
  const multi = splitEntry(entry, diffB, 2);
  const p = await patcher();
  const oldFetch = async (url) => {
    assert.ok(!url.endsWith("part0") && !url.endsWith("part1") &&
      !url.endsWith(".hdiff"), `must not fetch diff: ${url}`);
    return oldB;
  };
  // Memory diffReader serves the forced mem path with no fetch.
  const out = await applyRouteFile(p, multi, {
    fetchBytes: oldFetch,
    diffReader: memoryReader(diffB),
    stream: false,
  });
  assert.ok(Buffer.from(out).equals(newB));
  // Non-memory diffReader forces streaming; each part range is
  // re-verified (a stale cache fails loudly).
  const mid = multi.parts[0].bytes;
  const out2 = await applyRouteFile(p, multi, {
    fetchBytes: oldFetch,
    diffReader: partsReader(
      [diffB.subarray(0, mid), diffB.subarray(mid)]),
    stream: true,
  });
  assert.ok(Buffer.from(out2).equals(newB));
  // Tamper in the second part names the second part.
  const badSecond = Buffer.from(diffB);
  badSecond[mid + 3] ^= 0xff;
  await assert.rejects(
    applyRouteFile(p, multi, {
      fetchBytes: oldFetch,
      diffReader: memoryReader(badSecond),
    }),
    new RegExp(`diff sha mismatch: ${multi.parts[1].name}`));
  await assert.rejects(
    applyRouteFile(p, multi, {
      fetchBytes: oldFetch,
      diffReader: memoryReader(diffB.subarray(1)),
    }),
    /diff size mismatch/);
  await assert.rejects(
    applyRouteFile(p, multi, {
      fetchBytes: oldFetch,
      stream: false,
      diffReader: partsReader([diffB]),
    }),
    /needs the stream path/);
});

// Patcher methods are this-free closures, so a spread wrapper can
// count streaming-hash factory calls without changing behavior.
function countingPatcher(p) {
  let calls = 0;
  return {
    patcher: {
      ...p,
      createStreamingHash: (...args) => {
        calls++;
        return p.createStreamingHash(...args);
      },
    },
    count: () => calls,
  };
}

test("small files keep native one-shot hashing", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(92, 200_000, [[31, "small-native"]]);
  const { entry, diffB } = fixture(dir, "sn", oldB, newB);
  const p = await patcher();
  const fetch = async (url) => (url.endsWith(".hdiff") ? diffB : oldB);
  for (const stream of [false, true]) {
    const { patcher: cp, count } = countingPatcher(p);
    const out = await applyRouteFile(cp, entry, { fetchBytes: fetch, stream });
    assert.ok(Buffer.from(out).equals(newB));
    assert.equal(count(), 0, `stream=${stream} must not stream-hash`);
  }
  // Raw layer reports its mode: small kept outputs hash natively,
  // direct writers always hash live (no bytes to one-shot).
  const kept = await p.applyStream({
    old: memoryReader(oldB),
    diff: memoryReader(diffB),
    writer: collectWriter(newB.length),
    newSize: newB.length,
  });
  assert.equal(kept.liveHash, false);
  const chunks = [];
  const direct = await p.applyStream({
    old: memoryReader(oldB),
    diff: memoryReader(diffB),
    writer: { write: (c) => chunks.push(Buffer.from(c)) },
    newSize: newB.length,
  });
  assert.equal(direct.liveHash, true);
  assert.equal(direct.outSha256, sha(newB));
});

test("large files hash without digest copies", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const size = STREAM_HASH_THRESHOLD + 2 * 1024 * 1024;
  const oldB = seededBytes(90, size);
  const newB = seededBytes(91, size); // fully dissimilar: ~size diff
  const { entry, diffB } = fixture(dir, "big", oldB, newB);
  assert.ok(diffB.length > STREAM_HASH_THRESHOLD,
    `diff ${diffB.length} must clear the threshold`);
  const p = await patcher();
  const { patcher: cp, count } = countingPatcher(p);
  const out = await applyRouteFile(cp, entry, {
    fetchBytes: async (url) => (url.endsWith(".hdiff") ? diffB : oldB),
    stream: true,
    memoryBudgetBytes: 300 * 1024 * 1024,
  });
  assert.ok(Buffer.from(out).equals(newB));
  // Old slices + the part stream through the module: two route-layer
  // streaming hashes, zero one-shot copies of the 66 MB buffers.
  assert.equal(count(), 2);
  // Large kept outputs hash live during the write.
  const w = collectWriter(newB.length);
  const r = await p.applyStream({
    old: memoryReader(oldB),
    diff: memoryReader(diffB),
    writer: w,
    newSize: newB.length,
  });
  assert.equal(r.liveHash, true);
  assert.equal(r.outSha256, sha(newB));
  assert.ok(Buffer.from(w.result()).equals(newB));
});

test("mem path rejects stream-only options", async (t) => {
  needTools();
  const dir = mktmp(t, "slick-web-");
  const [oldB, newB] = edited(64, 50_000, [[3, "mem"]]);
  const { entry, diffB } = fixture(dir, "mem", oldB, newB);
  const p = await patcher();
  const fetch = async (url) => (url.endsWith(".hdiff") ? diffB : oldB);
  await assert.rejects(applyRouteFile(p, entry, {
    fetchBytes: fetch,
    stream: false,
    oldReader: partsReader([oldB]),
  }), /needs the stream path/);
  await assert.rejects(applyRouteFile(p, entry, {
    fetchBytes: fetch,
    stream: false,
    writer: collectWriter(),
  }), /needs the stream path/);
});

test("expected size refuses before entering apply stage", async t => {
  const dir = mktmp(t, "slick-cap-");
  const { oldB, diffB, entry } = fixture(dir, "cap", Buffer.alloc(1000), Buffer.alloc(2000));
  const p = await patcher();
  const stages = [];
  assert.throws(() => p.apply(oldB, diffB, s => stages.push(s), 1), /expected size/);
  assert.ok(!stages.includes("apply"));
  await assert.rejects(applyRouteFile(p, { ...entry, output_bytes: 1 }, {
    fetchBytes: async url => url.endsWith(".hdiff") ? diffB : oldB,
  }), /expected size/);
});

test("async streaming writers are refused and their rejection is observed", async t => {
  const dir = mktmp(t, "slick-async-");
  const { oldB, diffB, newB } = fixture(dir, "async", Buffer.alloc(1000), Buffer.alloc(2000));
  const p = await patcher();
  for (const write of [async () => {}, async () => { throw new Error("disk failed"); }]) {
    await assert.rejects(p.applyStream({ old: memoryReader(oldB), diff: memoryReader(diffB),
      newSize: newB.length, writer: { write } }), /async writer refused/);
  }
  assert.deepEqual(Buffer.from(p.apply(oldB, diffB)), newB);
});

test("OPFS failures abort and resume only verified committed parts", async t => {
  const dir = mktmp(t, "slick-resume-");
  const { entry, diffB } = fixture(dir, "resume", Buffer.alloc(4000), seededBytes(200, 4000));
  const multi = splitEntry(entry, diffB, 3);
  const opfs = fakeOpfs();
  const first = diffB.subarray(0, multi.parts[0].bytes);
  const original = await opfs.getFileHandle("joined", { create: true });
  const sink = await original.createWritable(); await sink.write(Buffer.from("previous")); await sink.close();
  await assert.rejects(spillPartsToOpfs(opfs, "joined", multi.parts, async url => {
    if (url === multi.parts[0].name) return first;
    throw new Error("offline");
  }), /offline/);
  assert.equal(opfs.files.get("joined").toString(), "previous");
  assert.equal(opfs.stats.aborts, 2);
  const requested = [];
  const reader = await spillPartsToOpfs(opfs, "joined", multi.parts, async url => {
    requested.push(url);
    const index = multi.parts.findIndex(p => p.name === url);
    const start = multi.parts.slice(0, index).reduce((n, p) => n + p.bytes, 0);
    return diffB.subarray(start, start + multi.parts[index].bytes);
  });
  assert.ok(!requested.includes(multi.parts[0].name));
  assert.deepEqual(Buffer.from(reader.pread(0, reader.size)), diffB);
  reader.close(); reader.close();
  assert.throws(() => reader.pread(0, 1), /closed/);
  const key = `slick-part-${multi.parts[0].sha256}-${multi.parts[0].bytes}`;
  opfs.files.set(key, Buffer.alloc(first.length));
  let refetched = false;
  const repaired = await spillPartsToOpfs(opfs, "joined", multi.parts, async url => {
    assert.equal(url, multi.parts[0].name); refetched = true; return first;
  });
  assert.ok(refetched); repaired.close();
});

test("download concurrency and memory budget select bounded spilling", async t => {
  const dir = mktmp(t, "slick-budget-");
  const { entry, oldB, newB, diffB } = fixture(dir, "budget", Buffer.alloc(8000), seededBytes(201, 8000));
  const multi = splitEntry(entry, diffB, 8);
  let active = 0, peak = 0;
  const fetchBytes = async url => {
    active++; peak = Math.max(peak, active);
    await new Promise(resolve => setTimeout(resolve, 2));
    active--;
    const index = multi.parts.findIndex(p => p.name === url);
    const start = multi.parts.slice(0, index).reduce((n, p) => n + p.bytes, 0);
    return diffB.subarray(start, start + multi.parts[index].bytes);
  };
  const p = await patcher();
  assert.deepEqual(Buffer.from(await applyRouteFile(p, multi, {
    oldReader: memoryReader(oldB), fetchBytes, downloadConcurrency: 2,
  })), newB);
  assert.equal(peak, 2);
  const opfs = fakeOpfs();
  const out = await applyRouteFile(p, multi, { oldReader: memoryReader(oldB), fetchBytes,
    opfsDir: opfs, memoryBudgetBytes: 1500 });
  assert.deepEqual(Buffer.from(out), newB);
  assert.ok([...opfs.files.keys()].every(name => !name.startsWith("slick-diff-")));
  await assert.rejects(applyRouteFile(p, multi, { oldReader: memoryReader(oldB), fetchBytes,
    memoryBudgetBytes: 1500 }), /provide opfsDir/);
});

test("async destination adapter verifies first and cleans staging on all failures", async t => {
  const dir = mktmp(t, "slick-dest-");
  const { entry, oldB, newB, diffB } = fixture(dir, "dest", Buffer.alloc(1000), seededBytes(202, 3000));
  const opfs = fakeOpfs();
  const p = await patcher();
  const options = { opfsDir: opfs, oldReader: memoryReader(oldB),
    fetchBytes: async () => diffB };
  let writes = [], closed = false, aborted = false;
  const writer = { async write(bytes) { writes.push(Buffer.from(bytes)); },
    async close() { closed = true; }, async abort() { aborted = true; } };
  await applyRouteFileToWritable(p, entry, writer, options);
  assert.deepEqual(Buffer.concat(writes), newB); assert.ok(closed); assert.ok(!aborted);
  writes = []; closed = false;
  await assert.rejects(applyRouteFileToWritable(p, { ...entry, to_sha256: "bad" }, writer, options), /sha mismatch/);
  assert.equal(writes.length, 0); assert.ok(aborted); assert.ok(!closed);
  await assert.rejects(applyRouteFileToWritable(p, entry, { ...writer,
    async write() { throw new Error("disk failed"); } }, options), /disk failed/);
  assert.equal(opfs.files.size, 0);
});

test("already cancelled routes do not fetch or allocate", async () => {
  const control = new AbortController(); control.abort();
  await assert.rejects(applyRouteFile({}, { path: "x", from_sha256: null,
    to_sha256: "x", output_bytes: 0, parts: [{ name: "x.diff", bytes: 0, sha256: "x" }] }, {
      signal: control.signal, fetchBytes: () => { throw new Error("should not fetch"); },
  }), { name: "AbortError" });
});

test("applyRouteFile forwards resume true and false to OPFS part caching", async t => {
  const dir = mktmp(t, "slick-resume-opt-");
  const { entry, oldB, newB, diffB } = fixture(dir, "resumeopt", Buffer.alloc(6000), seededBytes(203, 6000));
  const multi = splitEntry(entry, diffB, 8);
  const fetchBytes = async url => {
    const index = multi.parts.findIndex(p => p.name === url);
    const start = multi.parts.slice(0, index).reduce((n, p) => n + p.bytes, 0);
    return diffB.subarray(start, start + multi.parts[index].bytes);
  };
  const p = await patcher();

  const opfsKeep = fakeOpfs();
  const outKeep = await applyRouteFile(p, multi, {
    oldReader: memoryReader(oldB), fetchBytes, opfsDir: opfsKeep,
    memoryBudgetBytes: 1500, resume: true,
  });
  assert.deepEqual(Buffer.from(outKeep), newB);
  assert.equal([...opfsKeep.files.keys()].filter(name => name.startsWith("slick-part-")).length, multi.parts.length);

  const opfsDrop = fakeOpfs();
  const outDrop = await applyRouteFile(p, multi, {
    oldReader: memoryReader(oldB), fetchBytes, opfsDir: opfsDrop,
    memoryBudgetBytes: 1500, resume: false,
  });
  assert.deepEqual(Buffer.from(outDrop), newB);
  assert.equal([...opfsDrop.files.keys()].filter(name => name.startsWith("slick-part-")).length, 0);
});

test("applyRouteFileToWritable aborts destination on early failure and preserves primary error", async t => {
  const dir = mktmp(t, "slick-early-abort-");
  const { entry, oldB, diffB } = fixture(dir, "early", Buffer.alloc(1000), seededBytes(204, 2000));
  const p = await patcher();

  // Pre-aborted signal must abort the supplied writable.
  const control = new AbortController();
  control.abort();
  let abortedReason = null;
  const abortedWriter = {
    async write() {},
    async close() {},
    async abort(reason) { abortedReason = reason; },
  };
  await assert.rejects(
    applyRouteFileToWritable(p, entry, abortedWriter, { signal: control.signal, opfsDir: fakeOpfs() }),
    { name: "AbortError" });
  assert.equal(abortedReason?.name, "AbortError");

  // Failed OPFS initialization must abort the supplied writable.
  let initAborted = false;
  const failingOpfs = {
    async getFileHandle() { throw new Error("opfs init failed"); },
    async removeEntry() { throw new Error("should not be called"); },
  };
  await assert.rejects(
    applyRouteFileToWritable(p, entry, {
      async write() {}, async close() {}, async abort() { initAborted = true; },
    }, { opfsDir: failingOpfs }),
    /opfs init failed/);
  assert.ok(initAborted);

  // Cleanup failure must not obscure the primary error.
  const opfs = fakeOpfs();
  const badCleanupOpfs = {
    getFileHandle: (...args) => opfs.getFileHandle(...args),
    async removeEntry() { throw new Error("cleanup boom"); },
  };
  let cleanupPrimaryAborted = false;
  await assert.rejects(
    applyRouteFileToWritable(p, { ...entry, to_sha256: "bad" }, {
      async write() {}, async close() {}, async abort() { cleanupPrimaryAborted = true; },
    }, { opfsDir: badCleanupOpfs, oldReader: memoryReader(oldB), fetchBytes: async () => diffB }),
    /sha mismatch/);
  assert.ok(cleanupPrimaryAborted);

  // Cancellation during the final async write must abort rather than close.
  const finalCtrl = new AbortController();
  const finalEvents = [];
  await assert.rejects(
    applyRouteFileToWritable(p, entry, {
      async write() {
        finalEvents.push("write");
        finalCtrl.abort(new Error("cancelled during final write"));
      },
      async close() { finalEvents.push("close"); },
      async abort() { finalEvents.push("abort"); },
    }, {
      opfsDir: fakeOpfs(),
      oldReader: memoryReader(oldB),
      fetchBytes: async () => diffB,
      signal: finalCtrl.signal,
    }),
    /cancelled during final write/);
  assert.deepEqual(finalEvents, ["write", "abort"]);
});

test("applyRouteFileInWorker cooperatively cancels worker on progress callback exception", async () => {
  const { applyRouteFileInWorker } = await import("./worker-client.js");
  const events = [];
  const origWorker = globalThis.Worker;
  globalThis.Worker = class MockWorker {
    constructor() {
      this.terminated = false;
    }
    postMessage(msg) {
      events.push(`post:${msg.type}`);
      if (msg.type === "apply") {
        queueMicrotask(() => this.onmessage?.({ data: { type: "progress", progress: { bytes: 1, total: 2 } } }));
      } else if (msg.type === "cancel") {
        // Simulate worker running async cleanup before replying with error.
        setTimeout(() => {
          events.push("worker:cleanup-done");
          this.onmessage?.({ data: { type: "error", name: "AbortError", message: "aborted" } });
        }, 10);
      }
    }
    terminate() {
      this.terminated = true;
      events.push("terminate");
    }
  };
  try {
    const boom = new Error("ui progress failed");
    await assert.rejects(
      applyRouteFileInWorker({ path: "a" }, {
        outputFile: { createWritable: async () => ({}) },
        onProgress: () => { throw boom; },
      }),
      err => err === boom);
    assert.deepEqual(events, ["post:apply", "post:cancel", "worker:cleanup-done", "terminate"]);
  } finally {
    globalThis.Worker = origWorker;
  }
});
