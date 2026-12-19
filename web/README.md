# Shareable web patch helpers

One applier, one manifest shape, no toolchain. A web client patches a file
in three lines:

```js
import { createPatcher, applyRouteFile } from "./slick-patch.js";

const patcher = await createPatcher({ wasmUrl: "/static/hpatch.wasm" });
const bytes = await applyRouteFile(patcher, entry, { baseUrl: "/routes/v1-to-v2/" });
```

Small files patch in memory; large ones stream (see below). The call is
the same either way — `applyRouteFile` picks the path.

## Layout

- `slick-patch.js` — the shareable module (node + browsers, no deps).
  `createPatcher()` loads the wasm applier; `applyRouteFile()` fetches,
  hash-checks, applies, and re-checks one manifest entry.
- `hpatch/` — the wasm applier sources: vendored HPatch core + zstd
  decoder + in-module SHA-256, behind an 8-export C ABI (mem fast
  path + streaming patch + streaming hash), freestanding (no libc;
  three `env` imports back the stream path). `build.sh` produces
  `dist/hpatch.wasm` with the system clang, borrowing rustc's lld
  when no wasm-ld is installed. HPatch builds single-threaded
  (`-D_IS_USED_MULTITHREAD=0`).
- `route.py` — server-side planner: old dir + new dir -> manifest +
  diffs (see below).
- `test.mjs` — node tests (no framework): fixtures from the vendored
  hdiffz through both paths, bytes and failure paths (wrong base,
  corrupt diff, tampered output, bad fetch, malformed entries,
  reentrancy, empty files, unsafe locators, oversized outputs).
- `e2e.test.mjs` — plans real routes with `route.py` (default flags
  and sliced), applies every entry through the module, verifies the
  rebuilt tree byte-exact, including a streamed multi-part entry.
- `fixture.mjs` — seeded fixtures + auto-cleaned tmp dirs shared by both.
  Run: `node --test web/test.mjs web/e2e.test.mjs` (needs
  `third_party/build.sh` + `web/hpatch/build.sh` first).

## Route manifest shape (`slick-hdiff-route/v2`)

```json
{
  "schema": "slick-hdiff-route/v2",
  "from": "v1",
  "to": "v2",
  "format": "hdiff-sd",
  "level": 22,
  "hdiff": "HDiffPatch::hdiffz v5.1.3",
  "files": [
    {
      "path": "assets/pack.bin",
      "from_sha256": "<old bytes>",
      "to_sha256": "<new bytes>",
      "output_bytes": 62814208,
      "parts": [
        { "name": "assets/pack.bin.hdiff", "bytes": 13344333,
          "sha256": "<diff bytes>" }
      ]
    }
  ],
  "deleted": ["assets/pack.bak"],
  "client": {
    "slick-patch.js": "<shipped bytes>",
    "hpatch.wasm": "<shipped bytes>"
  }
}
```

Each file's diff ships as one or more `parts` (route.py `--slice-mb`,
default 32): piecemeal download, per-part sha, parallel fetch. Small
diffs keep a single part under the diff's own name. Identical files are
omitted (the client keeps its bytes); new files carry `from_sha256:
null` and apply against an empty base; removed files list under
top-level `deleted`. All names are locators, never filesystem paths:
`..`, absolute paths, and backslashes are refused on every side.

Trust contract: hpatch diffs carry no checksum, so a corrupt-but-
wellformed diff can decode to wrong bytes — native hpatchz accepts
such diffs too (verified). The raw layer (`apply`, `applyStream`)
therefore trusts its inputs as-is and documents it; the route layer
(`applyRouteFile`) hash-checks old, every part, and output, so a
corrupt fetch or a wrong base fails loudly. Ship the route layer.

## Two paths: memory and streaming

- Memory (`apply`): old + diff + new live in wasm linear memory
  (2 GiB cap). For small files. Reads classic (HDIFF12/13) and `-SD`
  (HDIFFSF20) diffs. Outputs past 2 GiB fail early with a hint to
  stream instead of dying at allocation.
- Streaming (`applyStream`): old and diff arrive through random-read
  callbacks, output leaves through a write callback. wasm-side memory
  stays ~11 MB however large the files (measured on a 300 MB file:
  0.41 s, byte-exact). Reads both formats.

`applyRouteFile` picks streaming past 512 MB combined size, whenever a
non-memory reader or a custom writer is involved, or when forced with
`stream: true/false`. Both paths verify identically and return the
same bytes (or `{ bytesWritten, sha256 }` with a custom writer).

Reads and writes go through small interfaces:

- Reader: `{ size, pread(offset, length) }`, sync, exact-or-throw.
  `memoryReader` / `partsReader` work anywhere; `blobReader` and
  `opfsReader` need a Worker (FileReaderSync and sync access handles
  are sync-only, and wasm imports cannot await).
- Writer: `{ write(chunk) }`, plus optional `result()` for collectors.
  The default collector preallocates the known output size: one buffer,
  no joins. Output is always hashed: natively when the writer keeps
  its bytes, in-module (~360 MB/s measured) during the write otherwise
  (a dependency-free pure-JS SHA-256 also ships for non-wasm use).

Memory model: the default call holds one copy each of old, diff
parts, and output — verification never copies full files. Past 64 MiB
(`STREAM_HASH_THRESHOLD`), hashing streams through the module in
1 MiB slices (old and parts) or live during writes (output) instead
of `crypto.subtle.digest`, which copies its input by spec; smaller
inputs keep the faster native one-shot. Fully bounded patching wires
all three explicitly: an `oldReader`, a `diffReader`, and a direct
writer. `spillPartsToOpfs` fetches parts into one OPFS file (verifying
each) and returns a sync reader over it — peak RAM drops to ~11 MB
plus one chunk per stream. True on-demand network fetch inside a read
is impossible (wasm imports are sync), so download-to-OPFS-then-read
is the bounded pattern, with a persistent cache as a bonus.

Worker recipe for a 1.4 GB file: old from an OPFS sync handle (or
`blobReader` over a fetched Blob), diff via `spillPartsToOpfs` +
`diffReader` (each part range re-verified, so a stale cache fails),
output appended to an OPFS file through a direct writer.

## route.py

```sh
.venv/bin/python web/route.py --old v1 --new v2 --out routes/v1-to-v2 \
    --from v1 --to v2 [--level 22] [--slice-mb 32] [--clean]
```

Emits the servable unit: `manifest.json`, diff parts, plus the exact
`slick-patch.js` + `hpatch.wasm` bytes the manifest pins. Diffs are
single-compressed HDIFFSF20, generated in process by the Python binding at
zstd level 22:
level 22 buys ~1% over level 10 at ~40% slower offline planning, and
`-SD`'s one zstd stream is what the streaming applier reads
sequentially. Each file is hashed once (compare and manifest share
it); refuses non-empty `--out` without `--clean`.

## Browser notes

- Serve `hpatch.wasm` as `application/wasm`.
- One apply at a time per patcher (`apply` and `applyStream` share the
  guard); sequential calls are fine. Use one patcher per worker if
  files patch in parallel workers.
- `onStage` (`fetch-old/verify-old/fetch-diff/reset/size/apply/
  verify-new`, plus `verify-diff` on the caller-reader diff path)
  drives progress UI; each stage fires on entry, so a throw means the
  last reported stage failed. The wasm apply itself is synchronous
  (sub-second for hundreds of MB).
- Hashing needs webcrypto (https/localhost) or node for the one-shot
  path; streaming hashing runs in the module and works anywhere.

## Bounded downloads, resume, and asynchronous output

`applyRouteFile` accepts `downloadConcurrency` (default 4),
`memoryBudgetBytes` (default 64 MiB), `signal`, `onProgress`, and `opfsDir`.
The budget bounds retained downloads, reserving half for assembly buffers.
It does not include caller-owned readers, output collection, WASM decoder
memory, or browser network buffers. Known large sources and oversized diffs
spill to OPFS automatically; a Worker can discover OPFS itself. Unknown-size
sources also use OPFS when available. Without OPFS a download that cannot
fit is refused. New routes include `from_bytes`; older entries remain valid.
Custom `fetchBytes` implementations materialize each part themselves and
must honor the supplied signal and byte budget; use default streaming fetch
for parts larger than that budget.

OPFS part caches use content hashes and lengths as keys. Every cached part
is reverified before reuse; interrupted downloads retain already committed,
verified parts. Failed writes/downloads abort their writable transaction.
Temporary assembled inputs are closed and removed when apply succeeds or
fails. Persistent `slick-part-*` files remain for resume; callers control
cache retention. `spillPartsToOpfs` returns a reader with idempotent `close()`;
callers using it directly own that handle and the assembled file's deletion.

The WASM writer interface is synchronous. Promise-returning `write` functions
are refused instead of being counted as completed writes. For an async
writable, use `applyRouteFileToWritable` inside a Worker. It stages output in
OPFS, verifies the final hash, then copies bounded chunks to the destination
and closes it. Failures abort the destination and remove staging files.
A transactional destination such as `FileSystemWritableFileStream` keeps
its previous contents if copying fails; generic sinks may expose partial
verified output and must implement their own rollback.

For the complete worker flow, including a user-selected output handle:

```js
import { applyRouteFileInWorker } from "slick-patcher/worker";

const report = await applyRouteFileInWorker(entry, {
  oldFile,                 // Blob/File supplied by your container or picker
  outputFile,              // FileSystemFileHandle
  baseUrl: "/routes/v1-to-v2/",
  memoryBudgetBytes: 32 * 1024 * 1024,
  signal: controller.signal,
  onProgress: ({ bytes, total }) => updateProgress(bytes, total),
});
```

The helper supplies a dedicated module Worker, a Blob reader, OPFS downloads,
and a staged output writer. Pass `workerUrl`/`wasmUrl` if your bundler moves
assets. Cancellation is cooperative during fetch and async copy; synchronous
WASM apply finishes before the worker can process a cancellation message.
Verified cached parts survive cancellation. This helper needs OPFS and
transferable file handles; browser tests exercise both Chromium and Firefox.

```sh
npm ci
npm run build
npm test
npm run test:types
npm run test:package
npx playwright install chromium firefox
npm run test:browser
npm pack --pack-destination dist
```
