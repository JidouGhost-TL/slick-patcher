// slick-patch.js — shareable web patch applier. No dependencies, no
// toolchain: import from a file URL, a bundler, or a <script> adjacent
// to hpatch.wasm.
//
// Two layers:
// - createPatcher(): raw old+diff -> new over the wasm applier, with
//   an in-memory fast path (apply) and a streaming path (applyStream)
//   that holds ~11 MB however large the files.
// - applyRouteFile(): manifest-driven: fetch/verify old + diff parts,
//   apply, verify the output. This is the layer most callers want:
//   every input and output is hash-checked, so a corrupt fetch or a
//   wrong base file fails loudly instead of producing a bad patch.
//
// Reads and writes go through small interfaces so custom hosts
// can patch from a folder, an ISO, or a zip instead of a URL:
// - Reader: { size, pread(offset, length) } plus optional .bytes when
//   memory-backed. memoryReader/partsReader work anywhere; blobReader
//   and opfsReader need a Worker (FileReaderSync / sync handles are
//   sync-only, and wasm imports cannot await).
// - Writer: { write(chunk) } plus optional result() for collectors.
//   Anything without result() streams (e.g. append to OPFS).
//
// Concurrency: one apply at a time per patcher (apply and applyStream
// share the guard and the wasm bump pool). Sequential calls are fine,
// even interleaved across files; reentrant calls are refused.

const MANIFEST_SCHEMA = "slick-hdiff-route/v2";

// Above this combined size (old + diff + output) applyRouteFile picks
// the stream path on its own: phones OOM far below the wasm 2 GiB cap.
const MEM_PATH_LIMIT = 512 * 1024 * 1024;
const MAX_SAFE = Number.MAX_SAFE_INTEGER;
// Sequential verify pre-pass chunk for non-memory readers.
const VERIFY_STEP = 1024 * 1024;
// One-shot hashing above this size streams through the module instead:
// crypto.subtle.digest copies its input by spec, doubling peak memory
// on large files, while the in-module hash runs bounded (~360 MB/s
// measured, against faster native hashing, but at one copy).
export const STREAM_HASH_THRESHOLD = 64 * 1024 * 1024;

function hex(bytes) {
  const parts = [];
  for (let i = 0; i < bytes.length; i++) {
    parts.push(bytes[i].toString(16).padStart(2, "0"));
  }
  return parts.join("");
}

async function sha256Hex(bytes) {
  if (globalThis.crypto?.subtle) {
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    return hex(new Uint8Array(digest));
  }
  if (typeof process === "object" && process.versions?.node) {
    const { createHash } = await import("node:crypto");
    return createHash("sha256").update(bytes).digest("hex");
  }
  throw new Error(
    "sha256 unavailable: this browser has no webcrypto (serve over " +
      "https or localhost) and this is not node"
  );
}

// Standalone streaming SHA-256 for callers hashing chunks themselves.
// (The module hashes streaming data in wasm instead — about a third
// faster — via patcher.createStreamingHash(); this stays dependency-
// free for non-wasm use.) Locked against node:crypto and NIST vectors
// in test.mjs.
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
  0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
  0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
  0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
  0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
  0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

export function createSha256() {
  const h = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ]);
  const w = new Uint32Array(64);
  const buf = new Uint8Array(64);
  let bufLen = 0;
  let total = 0;
  const rotr = (x, n) => (x >>> n) | (x << (32 - n));
  function block(p, off) {
    for (let i = 0; i < 16; i++) {
      w[i] =
        (p[off + i * 4] << 24) |
        (p[off + i * 4 + 1] << 16) |
        (p[off + i * 4 + 2] << 8) |
        p[off + i * 4 + 3];
    }
    for (let i = 16; i < 64; i++) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) | 0;
    }
    let a = h[0], b = h[1], c = h[2], d = h[3];
    let e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + s1 + ch + SHA256_K[i] + w[i]) | 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (s0 + maj) | 0;
      hh = g; g = f; f = e; e = (d + t1) | 0;
      d = c; c = b; b = a; a = (t1 + t2) | 0;
    }
    h[0] = (h[0] + a) | 0; h[1] = (h[1] + b) | 0;
    h[2] = (h[2] + c) | 0; h[3] = (h[3] + d) | 0;
    h[4] = (h[4] + e) | 0; h[5] = (h[5] + f) | 0;
    h[6] = (h[6] + g) | 0; h[7] = (h[7] + hh) | 0;
  }
  return {
    update(bytes) {
      const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
      total += u8.length;
      let off = 0;
      if (bufLen > 0) {
        const take = Math.min(64 - bufLen, u8.length);
        buf.set(u8.subarray(0, take), bufLen);
        bufLen += take;
        off = take;
        if (bufLen === 64) {
          block(buf, 0);
          bufLen = 0;
        }
      }
      while (off + 64 <= u8.length) {
        block(u8, off);
        off += 64;
      }
      if (off < u8.length) {
        buf.set(u8.subarray(off), 0);
        bufLen = u8.length - off;
      }
    },
    // Non-mutating: update() may continue afterwards.
    hex() {
      const save = h.slice();
      const saveBuf = buf.slice(0, bufLen);
      const tail = new Uint8Array(64);
      tail.set(saveBuf, 0);
      tail[bufLen] = 0x80;
      if (bufLen >= 56) {
        block(tail, 0);
        tail.fill(0);
      }
      // 64-bit big-endian bit length without overflowing doubles.
      const bitHi = Math.floor(total / 0x20000000);
      const bitLo = ((total % 0x20000000) * 8) >>> 0;
      tail[56] = (bitHi >>> 24) & 0xff;
      tail[57] = (bitHi >>> 16) & 0xff;
      tail[58] = (bitHi >>> 8) & 0xff;
      tail[59] = bitHi & 0xff;
      tail[60] = (bitLo >>> 24) & 0xff;
      tail[61] = (bitLo >>> 16) & 0xff;
      tail[62] = (bitLo >>> 8) & 0xff;
      tail[63] = bitLo & 0xff;
      block(tail, 0);
      const out = new Uint8Array(32);
      for (let i = 0; i < 8; i++) {
        out[i * 4] = (h[i] >>> 24) & 0xff;
        out[i * 4 + 1] = (h[i] >>> 16) & 0xff;
        out[i * 4 + 2] = (h[i] >>> 8) & 0xff;
        out[i * 4 + 3] = h[i] & 0xff;
      }
      h.set(save);
      return hex(out);
    },
  };
}

// A Reader serves exact synchronous slices: pread(offset, length)
// returns exactly `length` bytes or throws (short reads are errors,
// never silent). Offsets stay below 2^53 so sizes cross into wasm as
// exact f64s.
function checkReader(reader, what) {
  if (
    typeof reader !== "object" || reader === null ||
    typeof reader.size !== "number" ||
    !Number.isInteger(reader.size) || reader.size < 0 ||
    reader.size > MAX_SAFE || typeof reader.pread !== "function"
  ) {
    throw new Error(`${what} must be a Reader { size, pread }`);
  }
}

function checkPread(reader, offset, length) {
  if (
    !Number.isInteger(offset) || !Number.isInteger(length) ||
    offset < 0 || length < 0 || offset + length > reader.size
  ) {
    throw new Error(`read out of range: ${offset}+${length} of ${reader.size}`);
  }
}

export function memoryReader(bytes) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  const reader = {
    size: u8.length,
    bytes: u8,
    pread(offset, length) {
      checkPread(reader, offset, length);
      return u8.subarray(offset, offset + length);
    },
  };
  return reader;
}

// Random reads over ordered part buffers (route slices) with no
// concatenation: single-part reads are zero-copy subarrays.
export function partsReader(parts) {
  const list = parts.map((p) => (p instanceof Uint8Array ? p : new Uint8Array(p)));
  const starts = [];
  let size = 0;
  for (const p of list) {
    starts.push(size);
    size += p.length;
  }
  const reader = {
    size,
    pread(offset, length) {
      checkPread(reader, offset, length);
      if (length === 0) {
        return new Uint8Array(0);
      }
      // Binary search the part holding `offset`.
      let lo = 0, hi = list.length - 1;
      while (lo < hi) {
        const mid = (lo + hi + 1) >> 1;
        if (starts[mid] <= offset) {
          lo = mid;
        } else {
          hi = mid - 1;
        }
      }
      const first = list[lo].subarray(offset - starts[lo]);
      if (first.length >= length) {
        return first.subarray(0, length);
      }
      const out = new Uint8Array(length);
      out.set(first, 0);
      let done = first.length;
      for (let i = lo + 1; done < length; i++) {
        const take = Math.min(list[i].length, length - done);
        out.set(list[i].subarray(0, take), done);
        done += take;
      }
      return out;
    },
  };
  return reader;
}

// Worker-only: FileReaderSync does not exist on the main thread.
export function blobReader(blob) {
  if (typeof FileReaderSync === "undefined") {
    throw new Error(
      "blobReader needs a Worker: FileReaderSync is sync-only, and " +
      "wasm imports cannot await"
    );
  }
  const fr = new FileReaderSync();
  const reader = {
    size: blob.size,
    pread(offset, length) {
      checkPread(reader, offset, length);
      const data = new Uint8Array(fr.readAsArrayBuffer(
        blob.slice(offset, offset + length)
      ));
      if (data.length !== length) {
        throw new Error(`short blob read: ${offset}+${length}`);
      }
      return data;
    },
  };
  checkReader(reader, "blob");
  return reader;
}

// Worker-only: pass handle.getSize()'s owner, a FileSystemSyncAccessHandle
// from getSyncAccessHandle(). Size is read once, up front.
export function opfsReader(syncHandle) {
  if (!syncHandle || typeof syncHandle.read !== "function") {
    throw new Error(
      "opfsReader needs a FileSystemSyncAccessHandle (Worker-only)"
    );
  }
  const size = syncHandle.getSize();
  let closed = false;
  const reader = {
    close() {
      if (!closed) {
        closed = true;
        syncHandle.close();
      }
    },
    size,
    pread(offset, length) {
      if (closed) throw new Error("OPFS reader is closed");
      checkPread(reader, offset, length);
      const data = new Uint8Array(length);
      const got = syncHandle.read(data, { at: offset });
      if (got !== length) {
        throw new Error(`short OPFS read: ${offset}+${length}`);
      }
      return data;
    },
  };
  checkReader(reader, "OPFS handle");
  return reader;
}

// Collect output chunks. With a known size (the route layer always
// knows it), preallocates ONE buffer: no chunk array, no join, peak
// is exactly the file. Without a size, chunks with a cached join, so
// repeated result() calls are free. Either way result() returns a
// live view owned by the writer: copy it if you mutate.
export function collectWriter(expectedSize = null) {
  if (expectedSize !== null) {
    if (
      typeof expectedSize !== "number" ||
      !Number.isInteger(expectedSize) || expectedSize < 0 ||
      expectedSize > MAX_SAFE
    ) {
      throw new Error("collectWriter size must be a safe non-negative integer");
    }
    const buf = new Uint8Array(expectedSize);
    let written = 0;
    return {
      write(chunk) {
        if (!(chunk instanceof Uint8Array)) {
          throw new Error("collectWriter takes Uint8Array chunks");
        }
        if (written + chunk.length > buf.length) {
          throw new Error(
            `collectWriter overflow: ${written + chunk.length} > ${buf.length}`);
        }
        buf.set(chunk, written);
        written += chunk.length;
      },
      result() {
        return buf.subarray(0, written);
      },
    };
  }
  const chunks = [];
  let total = 0;
  let cached = null;
  return {
    write(chunk) {
      chunks.push(chunk);
      total += chunk.length;
      cached = null;
    },
    result() {
      if (cached === null) {
        const out = new Uint8Array(total);
        let off = 0;
        for (const c of chunks) {
          out.set(c, off);
          off += c.length;
        }
        cached = out;
      }
      return cached;
    },
  };
}

function checkWriter(writer) {
  if (
    typeof writer !== "object" || writer === null ||
    typeof writer.write !== "function"
  ) {
    throw new Error("writer must be { write(chunk) }");
  }
  if (writer.result !== undefined && typeof writer.result !== "function") {
    throw new Error("writer.result must be a function");
  }
}

// Drains a fetch Response (or any {arrayBuffer()}) to Uint8Array.
async function readBody(response) {
  if (!response.ok) {
    throw new Error(`fetch failed: ${response.status} ${response.url}`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

function joinUrl(base, name) {
  if (!base) {
    return name;
  }
  return base.replace(/\/+$/, "") + "/" + name.replace(/^\/+/, "");
}

function concatAll(arrays) {
  const total = arrays.reduce((n, a) => n + a.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const a of arrays) {
    out.set(a, off);
    off += a.length;
  }
  return out;
}

// Manifest names are locators, never filesystem paths: nothing that
// escapes its directory, on POSIX or Windows, reaches a fetch or a
// file write. (Mirrors the Rust locator rules.)
function checkLocator(name, what) {
  const bad = (why) => {
    throw new Error(`unsafe manifest ${what} ${JSON.stringify(name)}: ${why}`);
  };
  if (typeof name !== "string" || name.length === 0) {
    bad("empty");
  }
  if (name.includes("\\")) {
    bad("backslash");
  }
  if (name.startsWith("/") || /^[A-Za-z]:/.test(name)) {
    bad("absolute");
  }
  if (name === "." || name.endsWith("/")) {
    bad("not a file");
  }
  for (const seg of name.split("/")) {
    if (seg === "..") {
      bad("parent escape");
    }
    // Empty and dot segments can't escape, but they alias: a//b and
    // a/./b name the same file as a/b, which breaks part-name joins
    // and any caller comparing locators as strings.
    if (seg === "" || seg === ".") {
      bad("empty or dot segment");
    }
  }
}

/**
 * Load the wasm applier. Pass { wasmUrl } (browser: fetch) or
 * { wasmBytes } (node: read the file, or embed it).
 */
export async function createPatcher({ wasmUrl, wasmBytes } = {}) {
  let bytes = wasmBytes;
  if (!bytes) {
    const loadUrl = async (target) => {
      const url = new URL(target, import.meta.url);
      return url.protocol === "file:" && globalThis.process?.versions?.node
        ? new Uint8Array(await (await import("node:fs/promises")).readFile(url))
        : await readBody(await fetch(url));
    };
    if (wasmUrl) {
      bytes = await loadUrl(wasmUrl);
    } else {
      try {
        bytes = await loadUrl("../dist/hpatch.wasm");
      } catch (primaryError) {
        try {
          bytes = await loadUrl("./hpatch.wasm");
        } catch {
          throw primaryError;
        }
      }
    }
  }
  // Import slot: set for the duration of one applyStream, null
  // otherwise. The mem path never touches the imports.
  let io = null;
  const view = () => new Uint8Array(memory.buffer);
  // Full-or-error: a short or misaligned delivery answers -1 and the
  // C side fails the patch, never assembles a wrong byte.
  const importRead = (get, offset, len, ptr) => {
    try {
      if (!io || !Number.isInteger(offset) || !Number.isInteger(len) || len < 0) {
        return -1;
      }
      const chunk = get(io).pread(offset, len);
      if (!(chunk instanceof Uint8Array) || chunk.length !== len) {
        return -1;
      }
      view().set(chunk, ptr);
      return len;
    } catch {
      return -1;
    }
  };
  const { instance } = await WebAssembly.instantiate(bytes, {
    env: {
      old_read: (offset, len, ptr) => importRead((s) => s.old, offset, len, ptr),
      diff_read: (offset, len, ptr) => importRead((s) => s.diff, offset, len, ptr),
      out_write: (ptr, len) => {
        try {
          if (!io || !Number.isInteger(ptr) || !Number.isInteger(len) || len < 0) {
            return -1;
          }
          const buf = view();
          // slice() clamps: check bounds explicitly so a short chunk
          // can never pass as full.
          if (ptr < 0 || ptr + len > buf.byteLength) {
            return -1;
          }
          io.onChunk(buf.slice(ptr, ptr + len));
          return 0;
        } catch (error) {
          if (io) io.error = error;
          return -1;
        }
      },
    },
  });
  const {
    memory, hp_alloc, hp_reset, hp_new_size, hp_apply, hp_stream_patch,
    hp_sha_reset, hp_sha_update, hp_sha_sum,
  } = instance.exports;
  for (const [name, fn] of Object.entries({
    memory, hp_alloc, hp_reset, hp_new_size, hp_apply, hp_stream_patch,
    hp_sha_reset, hp_sha_update, hp_sha_sum,
  })) {
    if (fn === undefined) {
      throw new Error(`wasm module lacks export: ${name}`);
    }
  }
  // JS owns every pool reset, and counts them: a streaming hash's
  // scratch buffer dies at the next reset, so each hash pins the
  // generation its scratch was allocated in and refuses to run past it.
  let poolGen = 0;
  const reset = () => {
    hp_reset();
    poolGen++;
  };
  const put = (data) => {
    // Zero-length inputs (empty base for new files) still need a live
    // pointer: the patcher never reads them, but null is reserved for
    // allocation failure.
    const ptr = hp_alloc(Math.max(1, data.length));
    if (!ptr) {
      throw new Error("wasm out of memory");
    }
    view().set(data, ptr); // refresh: alloc may have grown memory
    return ptr;
  };
  let inside = false;
  // The sha state is a module singleton: exactly one live hash. Each
  // factory call mints a token and retires the previous one, so an
  // interleaved or finished hash fails loudly instead of mixing state.
  let shaToken = 0;

  const createStreamingHash = () => {
    hp_sha_reset();
    const mine = ++shaToken;
    let scratch = 0;
    let scratchGen = -1;
    let finished = false;
    const check = () => {
      if (mine !== shaToken) {
        throw new Error("streaming hash interleaved: finish one at a time");
      }
      if (finished) {
        throw new Error("streaming hash already finished");
      }
      if (scratch !== 0 && scratchGen !== poolGen) {
        throw new Error("streaming hash invalidated by pool reset");
      }
    };
    return {
      update(bytes) {
        check();
        const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
        for (let off = 0; off < u8.length; off += VERIFY_STEP) {
          if (!scratch) {
            // Lazy on purpose: this always post-dates the last reset,
            // including hp_stream_patch's (JS resets before calling it).
            scratch = hp_alloc(VERIFY_STEP);
            if (!scratch) {
              throw new Error("wasm out of memory");
            }
            scratchGen = poolGen;
          }
          const chunk = u8.subarray(off, off + VERIFY_STEP);
          view().set(chunk, scratch);
          if (!hp_sha_update(scratch, chunk.length)) {
            throw new Error("wasm sha failed");
          }
        }
      },
      hex() {
        check();
        finished = true;
        const out = hp_alloc(32);
        if (!out || !hp_sha_sum(out)) {
          throw new Error("wasm sha failed");
        }
        return hex(view().slice(out, out + 32));
      },
    };
  };

  return {
    createStreamingHash,
    /**
     * Apply `diffBytes` to `oldBytes`, return the new file. Both inputs
     * are trusted as-is: verify their shas BEFORE calling (applyRouteFile
     * does this for you). Refuses reentrant calls. onStage fires as each
     * stage is ENTERED; a throw means the last reported stage failed.
     * Reads classic and -SD diffs; outputs past 2 GiB need applyStream.
     * Optional expectedSize refuses a mismatched header before allocating output.
     */
    apply(oldBytes, diffBytes, onStage, expectedSize = null) {
      if (inside) {
        throw new Error("reentrant apply() refused: one at a time");
      }
      inside = true;
      try {
        onStage?.("reset");
        reset();
        const oldPtr = put(oldBytes);
        const diffPtr = put(diffBytes);
        onStage?.("size");
        // wasm i32 returns are signed: HP_BAD_DIFF arrives as -1,
        // HP_TOO_BIG as -2. 0 is a legal empty output, not an error.
        const newSize = hp_new_size(diffPtr, diffBytes.length);
        if (newSize === -2) {
          throw new Error(
            "output exceeds the in-memory path (2 GiB): use applyStream"
          );
        }
        if (newSize < 0) {
          throw new Error("not a readable hdiff patch");
        }
        if (expectedSize !== null && newSize !== expectedSize) {
          throw new Error("HDiff output size differs from expected size");
        }
        const outPtr = hp_alloc(Math.max(1, newSize));
        if (!outPtr) {
          throw new Error("wasm out of memory");
        }
        onStage?.("apply");
        if (!hp_apply(oldPtr, oldBytes.length, diffPtr, diffBytes.length,
                      outPtr, newSize)) {
          throw new Error("patch failed (corrupt diff or wrong base?)");
        }
        // Copy out: the next apply reuses this memory.
        return view().slice(outPtr, outPtr + newSize);
      } finally {
        inside = false;
      }
    },

    /**
     * Stream `old` + `diff` readers into `writer`: { old, diff, writer,
     * newSize, onStage }. Inputs are trusted as-is (verify first, as
     * applyRouteFile does). The output sha is always computed —
     * native one-shot for small kept outputs, incrementally during
     * write otherwise (past STREAM_HASH_THRESHOLD a one-shot would
     * copy the whole output) — and returned with the byte count and
     * the hashing mode for the caller to check:
     * { bytesWritten, outSha256, liveHash }.
     */
    async applyStream({ old, diff, writer, newSize, onStage }) {
      checkReader(old, "old");
      checkReader(diff, "diff");
      checkWriter(writer);
      if (
        typeof newSize !== "number" || !Number.isInteger(newSize) ||
        newSize < 0 || newSize > MAX_SAFE
      ) {
        throw new Error("newSize must be a safe non-negative integer");
      }
      if (inside) {
        throw new Error("reentrant applyStream() refused: one at a time");
      }
      inside = true;
      try {
        onStage?.("reset");
        reset(); // hp_stream_patch needs a reset pool; JS owns resets
        onStage?.("apply");
        const keep = typeof writer.result === "function";
        const live = !keep || newSize > STREAM_HASH_THRESHOLD;
        const hasher = live ? createStreamingHash() : null;
        let bytesWritten = 0;
        io = {
          old,
          diff,
          onChunk: (chunk) => {
            const result = writer.write(chunk);
            if (result && typeof result.then === "function") {
              // Observe rejected promises, but never count an unfinished write.
              Promise.resolve(result).catch(() => {});
              throw new Error("async writer refused: use applyRouteFileToWritable");
            }
            hasher?.update(chunk);
            bytesWritten += chunk.length;
          },
        };
        try {
          if (!hp_stream_patch(old.size, diff.size, newSize)) {
            if (io.error) throw io.error;
            throw new Error(
              "stream patch failed (corrupt diff, wrong base or sizes, " +
              "short read, or write error)"
            );
          }
        } finally {
          io = null;
        }
        const outSha256 = !live
          ? await sha256Hex(writer.result())
          : hasher.hex();
        return { bytesWritten, outSha256, liveHash: live };
      } finally {
        inside = false;
      }
    },
  };
}

function checkEntry(entry) {
  const where = entry?.path || "<unknown>";
  if (typeof entry !== "object" || entry === null) {
    throw new Error(`malformed manifest entry: ${where}`);
  }
  for (const field of ["path", "to_sha256", "output_bytes", "parts"]) {
    if (entry[field] === undefined || entry[field] === null) {
      if (field === "parts" && entry.patch !== undefined) {
        throw new Error(
          `manifest entry ${where} uses the v1 single-patch layout; ` +
          `regenerate with route.py (${MANIFEST_SCHEMA})`
        );
      }
      throw new Error(
        `manifest entry ${where} lacks required field: ${field}`);
    }
  }
  // from_sha256 may be null (new file) but must be PRESENT.
  if (!("from_sha256" in entry)) {
    throw new Error(
      `manifest entry ${where} lacks required field: from_sha256`);
  }
  if (entry.from_sha256 !== null && typeof entry.from_sha256 !== "string") {
    throw new Error(`manifest entry ${where} has a bad from_sha256`);
  }
  if (entry.from_bytes !== undefined && (!Number.isSafeInteger(entry.from_bytes) || entry.from_bytes < 0)) {
    throw new Error(`manifest entry ${where} has a bad from_bytes`);
  }
  checkLocator(entry.path, "path");
  if (typeof entry.to_sha256 !== "string") {
    throw new Error(`manifest entry ${where} has a bad to_sha256`);
  }
  if (
    typeof entry.output_bytes !== "number" ||
    !Number.isInteger(entry.output_bytes) || entry.output_bytes < 0 ||
    entry.output_bytes > MAX_SAFE
  ) {
    throw new Error(`manifest entry ${where} has a bad output_bytes`);
  }
  if (!Array.isArray(entry.parts) || entry.parts.length === 0) {
    throw new Error(`manifest entry ${where} needs a non-empty parts list`);
  }
  for (const part of entry.parts) {
    if (typeof part?.name !== "string") {
      throw new Error(`manifest entry ${where} has a part without a name`);
    }
    checkLocator(part.name, "part");
    if (
      typeof part.bytes !== "number" || !Number.isInteger(part.bytes) ||
      part.bytes < 0 || part.bytes > MAX_SAFE
    ) {
      throw new Error(
        `manifest entry ${where} part ${part.name} has bad bytes`);
    }
    if (typeof part.sha256 !== "string") {
      throw new Error(
        `manifest entry ${where} part ${part.name} lacks a sha256`);
    }
  }
}

// Hash a non-memory reader with a sequential pre-pass (old files are
// read out of order during apply, so the streaming hasher cannot ride
// along). Memory readers hash natively from .bytes instead.
// Hash [offset, offset+length) of a reader: natively for small bytes
// in hand, in-module past STREAM_HASH_THRESHOLD (subtle would copy)
// and for every external reader. Holds no awaits while hashing: the
// wasm hash runs atomically, which the serial discipline needs.
async function hashReaderRange(patcher, reader, offset, length) {
  if (
    reader.bytes instanceof Uint8Array &&
    length <= STREAM_HASH_THRESHOLD
  ) {
    return sha256Hex(reader.bytes.subarray(offset, offset + length));
  }
  const hasher = patcher.createStreamingHash();
  const end = offset + length;
  for (let off = offset; off < end; off += VERIFY_STEP) {
    hasher.update(reader.pread(off, Math.min(VERIFY_STEP, end - off)));
  }
  return hasher.hex();
}

async function verifyReader(patcher, reader, wantSha, what, where) {
  const got = await hashReaderRange(patcher, reader, 0, reader.size);
  if (got !== wantSha) {
    throw new Error(`${what} sha mismatch: ${where}`);
  }
}

// Verify each manifest part against its byte range of a caller-
// provided diff reader (ranges tile the reader in part order).
async function verifyDiffRanges(patcher, diff, parts, entry) {
  const total = parts.reduce((n, p) => n + p.bytes, 0);
  if (diff.size !== total) {
    throw new Error(
      `diff size mismatch: ${entry.path} reader holds ${diff.size}, ` +
      `manifest sums ${total}`);
  }
  let off = 0;
  for (const part of parts) {
    const got = await hashReaderRange(patcher, diff, off, part.bytes);
    if (got !== part.sha256) {
      throw new Error(`diff sha mismatch: ${part.name}`);
    }
    off += part.bytes;
  }
}

/**
 * Fetch entry parts into one OPFS file and return a sync reader over
 * it: the diff side of a fully bounded patch (network -> disk ->
 * random reads, O(1) RAM), with a persistent cache as a bonus. Each
 * part is size+sha verified as it lands, so a corrupt fetch fails
 * before the reader exists. `opfsDir` needs getFileHandle(); creating
 * the sync handle needs a Worker, like opfsReader.
 */
export async function spillPartsToOpfs(opfsDir, fileName, parts, fetchBytes = null,
                                       baseUrl = "", options = {}) {
  checkLocator(fileName, "spill file");
  if (fileName.includes("/")) throw new Error("spill file must be a single name");
  if (!opfsDir || typeof opfsDir.getFileHandle !== "function") {
    throw new Error("spillPartsToOpfs needs an OPFS directory handle");
  }
  checkEntry({ path: fileName, from_sha256: null, to_sha256: "",
               output_bytes: 0, parts });
  const { signal, onProgress, resume = true,
          memoryBudgetBytes = 64 * 1024 * 1024 } = options;
  checkBudget(memoryBudgetBytes);
  const step = Math.min(1024 * 1024, memoryBudgetBytes);
  const handle = await opfsDir.getFileHandle(fileName, { create: true });
  const writable = await handle.createWritable();
  let completed = 0;
  try {
    for (const part of parts) {
      signal?.throwIfAborted();
      // Each committed cache file is independent: a later failure does not
      // discard verified earlier parts. Never trust a filename as proof.
      const cacheName = `slick-part-${part.sha256}-${part.bytes}`;
      let cached = null;
      if (resume) {
        try {
          const cache = await opfsDir.getFileHandle(cacheName);
          const blob = await cache.getFile();
          if (blob.size === part.bytes && await hashBlob(blob, step, signal) === part.sha256) {
            cached = blob;
          }
        } catch (error) {
          signal?.throwIfAborted();
          if (error.name !== "NotFoundError") throw error;
        }
      }
      if (!cached) {
        const cache = await opfsDir.getFileHandle(cacheName, { create: true });
        const sink = await cache.createWritable();
        let count = 0;
        const hash = createSha256();
        try {
          await downloadChunks(joinUrl(baseUrl, part.name), fetchBytes, step,
            signal, async chunk => {
              count += chunk.length;
              if (count > part.bytes) throw new Error(`diff size mismatch: ${part.name}`);
              hash.update(chunk);
              await sink.write(chunk);
              onProgress?.({ stage: "download", name: part.name,
                             bytes: completed + count, total: partsTotal(parts) });
            }, memoryBudgetBytes);
          if (count !== part.bytes) throw new Error(`diff size mismatch: ${part.name}`);
          if (hash.hex() !== part.sha256) throw new Error(`diff sha mismatch: ${part.name}`);
          await sink.close();
        } catch (error) {
          await sink.abort().catch(() => {});
          throw error;
        }
        cached = await cache.getFile();
      }
      for (let off = 0; off < cached.size; off += step) {
        signal?.throwIfAborted();
        await writable.write(await cached.slice(off, off + step).arrayBuffer());
      }
      completed += part.bytes;
      onProgress?.({ stage: "cached", name: part.name,
                     bytes: completed, total: partsTotal(parts) });
      if (!resume) await opfsDir.removeEntry(cacheName);
    }
    await writable.close();
  } catch (error) {
    await writable.abort().catch(() => {});
    throw error;
  }
  return opfsReader(await handle.createSyncAccessHandle());
}

function checkBudget(bytes) {
  if (!Number.isSafeInteger(bytes) || bytes < 1) {
    throw new Error("memoryBudgetBytes must be a positive safe integer");
  }
}
function partsTotal(parts) {
  const total = parts.reduce((n, p) => n + p.bytes, 0);
  if (!Number.isSafeInteger(total)) throw new Error("part sizes exceed safe integer range");
  return total;
}
async function hashBlob(blob, step, signal) {
  const hash = createSha256();
  for (let off = 0; off < blob.size; off += step) {
    signal?.throwIfAborted();
    hash.update(new Uint8Array(await blob.slice(off, off + step).arrayBuffer()));
  }
  return hash.hex();
}
async function downloadChunks(url, fetchBytes, step, signal, consume, budget = step) {
  if (fetchBytes) {
    const bytes = await fetchBytes(url, { signal });
    signal?.throwIfAborted();
    if (!(bytes instanceof Uint8Array)) throw new Error("fetchBytes must return Uint8Array");
    // Custom byte fetchers already materialize their part; bound that allocation.
    if (bytes.length > budget) throw new Error("custom fetchBytes part exceeds download chunk budget; use default fetch or smaller parts");
    await consume(bytes);
    return;
  }
  const response = await fetch(url, { signal });
  if (!response.ok) throw new Error(`fetch failed: ${response.status} ${url}`);
  const reader = response.body.getReader();
  try {
    for (;;) {
      signal?.throwIfAborted();
      const { value, done } = await reader.read();
      if (done) break;
      for (let off = 0; off < value.length; off += step) {
        signal?.throwIfAborted();
        await consume(value.subarray(off, off + step));
      }
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

async function fetchBounded(url, fetchBytes, limit, signal) {
  if (fetchBytes) {
    const data = await fetchBytes(url, { signal });
    signal?.throwIfAborted();
    if (!(data instanceof Uint8Array)) throw new Error("fetchBytes must return Uint8Array");
    if (data.length > limit) throw new Error("download exceeds byte limit or memoryBudgetBytes");
    return data;
  }
  const chunks = [];
  let total = 0;
  await downloadChunks(url, null, Math.max(1, Math.min(limit, 1024 * 1024)), signal, chunk => {
    total += chunk.length;
    if (total > limit) throw new Error("download exceeds byte limit or memoryBudgetBytes");
    chunks.push(chunk);
  });
  return concatAll(chunks);
}
async function spillSourceToOpfs(directory, name, url, fetchBytes, options) {
  const { signal, memoryBudgetBytes, expectedBytes, expectedSha256 } = options;
  const file = await directory.getFileHandle(name, { create: true });
  let sink;
  try {
    sink = await file.createWritable();
    let count = 0;
    const hash = createSha256();
    await downloadChunks(url, fetchBytes, Math.min(memoryBudgetBytes, 1024 * 1024),
      signal, async bytes => {
        count += bytes.length;
        if (expectedBytes !== undefined && count > expectedBytes) throw new Error("base file size mismatch");
        hash.update(bytes);
        await sink.write(bytes);
      }, memoryBudgetBytes);
    if (expectedBytes !== undefined && count !== expectedBytes) throw new Error("base file size mismatch");
    if (hash.hex() !== expectedSha256) throw new Error("base file sha mismatch");
    await sink.close();
    return opfsReader(await file.createSyncAccessHandle());
  } catch (error) {
    if (sink) await sink.abort().catch(() => {});
    await directory.removeEntry(name).catch(() => {});
    throw error;
  }
}

async function mapLimited(items, concurrency, fn) {
  const results = new Array(items.length);
  let next = 0;
  let failed = false;
  let firstError;
  await Promise.all(Array.from({ length: Math.min(concurrency, items.length) }, async () => {
    while (!failed && next < items.length) {
      const index = next++;
      try { results[index] = await fn(items[index]); }
      catch (error) { if (!failed) firstError = error; failed = true; }
    }
  }));
  if (failed) throw firstError;
  return results;
}

/**
 * Patch one route-manifest file entry. `entry` shape (see web/README.md):
 * { path, from_sha256, to_sha256, output_bytes, parts: [{ name, bytes,
 * sha256 }] }. `from_sha256: null` means a new file (empty base, no old
 * fetch). `fetchBytes(url)` defaults to fetch(); `oldPath` defaults to
 * entry.path; part URLs resolve against `baseUrl`.
 *
 * Sources and sinks:
 * - `oldReader`: a Reader for the base file (folder/ISO/zip/OPFS...).
 *   Default fetches the bytes and hashes them natively.
 * - `diffReader`: a Reader over the concatenated parts (see
 *   spillPartsToOpfs for the bounded OPFS-backed one). Each part's
 *   range is re-verified against the manifest, so a stale cache fails
 *   loudly. Default fetches and verifies every part.
 * - `writer`: a Writer for the output. Default collects (preallocated)
 *   and returns the bytes; a custom writer implies the stream path
 *   and changes the return to { bytesWritten, sha256 }.
 * - `stream`: true forces streaming, false forces in-memory (which
 *   needs memory readers and rejects custom writers). Default picks
 *   streaming past MEM_PATH_LIMIT combined bytes, or whenever a
 *   non-memory reader is involved.
 */
export async function applyRouteFile(patcher, entry, options = {}) {
  checkEntry(entry);
  const {
    baseUrl = "",
    oldPath = entry.path,
    oldUrl = null,
    fetchBytes = null,
    signal,
    downloadConcurrency = 4,
    memoryBudgetBytes = 64 * 1024 * 1024,
    opfsDir = null,
    onProgress,
    resume = true,
    oldReader = null,
    diffReader = null,
    writer = null,
    stream = null,
    onStage,
  } = options;
  if (oldReader !== null) {
    checkReader(oldReader, "oldReader");
  }
  if (diffReader !== null) {
    checkReader(diffReader, "diffReader");
  }
  if (writer !== null) {
    checkWriter(writer);
  }
  checkBudget(memoryBudgetBytes);
  if (!Number.isSafeInteger(downloadConcurrency) || downloadConcurrency < 1) {
    throw new Error("downloadConcurrency must be a positive safe integer");
  }
  signal?.throwIfAborted();
  const ownedReaders = [];
  const getDirectory = async () => opfsDir ?? (
    typeof FileReaderSync !== "undefined" && globalThis.navigator?.storage?.getDirectory
      ? await navigator.storage.getDirectory() : null);
  let downloadedOldBytes = 0;
  try {
    // New files carry from_sha256: null and diff against an empty base.
    let old;
    if (entry.from_sha256 === null) {
      old = memoryReader(new Uint8Array(0));
    } else if (oldReader) {
      old = oldReader;
    } else {
      onStage?.("fetch-old");
      const url = oldUrl || joinUrl(baseUrl, oldPath);
      const directory = await getDirectory();
      // A supplied Reader is caller-owned. A downloaded source is ours, so
      // prefer disk when its known size cannot fit, or its size is unknown.
      if (directory && (entry.from_bytes === undefined || entry.from_bytes > memoryBudgetBytes / 2)) {
        const name = `slick-source-${crypto.randomUUID()}`;
        const reader = await spillSourceToOpfs(directory, name, url, fetchBytes,
          { signal, memoryBudgetBytes, expectedBytes: entry.from_bytes,
            expectedSha256: entry.from_sha256 });
        ownedReaders.push({ reader, directory, name });
        old = reader;
      } else {
        const limit = Math.floor(memoryBudgetBytes / 2);
        const data = await fetchBounded(url, fetchBytes, limit, signal);
        old = memoryReader(data);
        downloadedOldBytes = data.length;
      }
    }
    if (entry.from_sha256 !== null) {
      onStage?.("verify-old");
      await verifyReader(patcher, old, entry.from_sha256, "base file", entry.path);
    }
    let diff;
    let diffSize;
    let fetched = null; // part bytes (fetch path only; joined lazily)
    if (diffReader) {
      onStage?.("verify-diff");
      await verifyDiffRanges(patcher, diffReader, entry.parts, entry);
      diff = diffReader;
      diffSize = diff.size;
    } else if (partsTotal(entry.parts) + downloadedOldBytes > memoryBudgetBytes / 2) {
      const directory = await getDirectory();
      if (!directory) throw new Error("diff exceeds memoryBudgetBytes: provide opfsDir in a Worker or a diffReader");
      onStage?.("fetch-diff");
      const spillName = `slick-diff-${crypto.randomUUID()}`;
      try {
        diff = await spillPartsToOpfs(directory, spillName, entry.parts, fetchBytes,
          baseUrl, { signal, onProgress, memoryBudgetBytes, resume });
      } catch (error) {
        await directory.removeEntry(spillName).catch(() => {});
        throw error;
      }
      ownedReaders.push({ reader: diff, directory, name: spillName });
      diffSize = diff.size;
    } else {
      onStage?.("fetch-diff");
      fetched = await mapLimited(entry.parts, downloadConcurrency, async (part) => {
        signal?.throwIfAborted();
        let data;
        try { data = await fetchBounded(joinUrl(baseUrl, part.name), fetchBytes, part.bytes, signal); }
        catch (error) {
          if (error.message === "download exceeds byte limit or memoryBudgetBytes") {
            throw new Error(`diff size mismatch: ${part.name}`);
          }
          throw error;
        }
        if (data.length !== part.bytes) {
          throw new Error(`diff size mismatch: ${part.name}`);
        }
        // Range-hashed, not one-shot: huge slices must not copy.
        const got = await hashReaderRange(patcher, memoryReader(data), 0,
                                          data.length);
        if (got !== part.sha256) {
          throw new Error(`diff sha mismatch: ${part.name}`);
        }
        signal?.throwIfAborted();
        return data;
      });
      diff = partsReader(fetched);
      diffSize = fetched.reduce((n, p) => n + p.length, 0);
    }
    signal?.throwIfAborted();
    // Fetched parts are always mem-eligible (concatenated lazily); an
    // external diffReader only when it holds its bytes.
    const diffMem = fetched !== null || diff.bytes instanceof Uint8Array;
    const useStream = stream ?? (
      writer !== null || !(old.bytes instanceof Uint8Array) || !diffMem ||
      old.size + diffSize + entry.output_bytes > MEM_PATH_LIMIT
    );
    if (!useStream) {
      if (writer !== null) {
        throw new Error("a custom writer needs the stream path");
      }
      if (!(old.bytes instanceof Uint8Array)) {
        throw new Error("a non-memory oldReader needs the stream path");
      }
      const diffBytes = fetched !== null
        ? (fetched.length === 1 ? fetched[0] : concatAll(fetched))
        : diff.bytes ?? null;
      if (!(diffBytes instanceof Uint8Array)) {
        throw new Error("a non-memory diffReader needs the stream path");
      }
      // patcher.apply reports its own reset/size/apply stages.
      const out = patcher.apply(old.bytes, diffBytes, onStage, entry.output_bytes);
      onStage?.("verify-new");
      if (out.length !== entry.output_bytes) {
        throw new Error(`output size mismatch: ${entry.path}`);
      }
      if ((await sha256Hex(out)) !== entry.to_sha256) {
        throw new Error(`output sha mismatch: ${entry.path}`);
      }
      return out;
    }
    // Sized: the output buffer is allocated once, never joined.
    const sink = writer ?? collectWriter(entry.output_bytes);
    const { bytesWritten, outSha256 } = await patcher.applyStream({
      old,
      diff,
      writer: sink,
      newSize: entry.output_bytes,
      onStage,
    });
    onStage?.("verify-new");
    if (bytesWritten !== entry.output_bytes) {
      throw new Error(`output size mismatch: ${entry.path}`);
    }
    if (outSha256 !== entry.to_sha256) {
      throw new Error(`output sha mismatch: ${entry.path}`);
    }
    if (typeof sink.result === "function") {
      return sink.result();
    }
    return { bytesWritten, sha256: outSha256 };
  } finally {
    // Only readers created by this call are closed; supplied readers stay owned
    // by their caller. Attempt every cleanup even if one deletion fails.
    const failures = [];
    for (const owned of ownedReaders) {
      try { owned.reader.close(); await owned.directory.removeEntry(owned.name); }
      catch (error) { failures.push(error); }
    }
    if (failures.length) throw new AggregateError(failures, "OPFS cleanup failed");
  }
}

export { MANIFEST_SCHEMA };

/** Worker-only adapter: synchronous WASM writes go to a temporary OPFS file.
 * After verification, copy bounded chunks to the async destination. Owns and
 * closes/aborts the destination; always closes and removes its staging file.
 */
export async function applyRouteFileToWritable(patcher, entry, writable, options = {}) {
  for (const method of ["write", "close", "abort"]) {
    if (typeof writable?.[method] !== "function") throw new Error(`writable lacks ${method}()`);
  }
  let directory = null;
  let name = null;
  let stagingCreated = false;
  let access = null;
  let primaryError = null;
  try {
    options.signal?.throwIfAborted();
    const step = Math.min(options.memoryBudgetBytes ?? 64 * 1024 * 1024, 1024 * 1024);
    checkBudget(step);
    directory = options.opfsDir ?? await navigator.storage.getDirectory();
    name = `slick-output-${crypto.randomUUID()}`;
    const file = await directory.getFileHandle(name, { create: true });
    stagingCreated = true;
    access = await file.createSyncAccessHandle();
    access.truncate(0);
    let offset = 0;
    const result = await applyRouteFile(patcher, entry, {
      ...options, opfsDir: directory,
      writer: { write(chunk) {
        const count = access.write(chunk, { at: offset });
        if (count !== chunk.length) throw new Error("short OPFS output write");
        offset += count;
      } },
    });
    access.flush();
    access.close();
    access = null;
    const blob = await file.getFile();
    for (let off = 0; off < blob.size; off += step) {
      options.signal?.throwIfAborted();
      await writable.write(new Uint8Array(await blob.slice(off, off + step).arrayBuffer()));
    }
    options.signal?.throwIfAborted();
    await writable.close();
    return result;
  } catch (error) {
    primaryError = error;
    await writable.abort(error).catch(() => {});
    throw error;
  } finally {
    let cleanupError = null;
    if (access) {
      try { access.close(); } catch (err) { cleanupError ??= err; }
    }
    if (directory && stagingCreated) {
      try { await directory.removeEntry(name); } catch (err) { cleanupError ??= err; }
    }
    if (!primaryError && cleanupError) {
      throw cleanupError;
    }
  }
}
