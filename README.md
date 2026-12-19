# slick-patcher

**Multi-gigabyte binary delta patching for the browser, Node.js, Rust, and Python — powered by HDiffPatch + Zstandard, with zero backend required.**

`slick-patcher` wraps pinned [HDiffPatch](https://github.com/sisong/HDiffPatch) (`v5.1.3`) and [Zstandard](https://github.com/facebook/zstd) (`v1.5.7`) in a complete, cryptographically verified patch delivery toolchain:

- **Stream multi-GB patches in a browser tab without OOMs**: Freestanding `hpatch.wasm` (HDiffPatch + zstd + streaming SHA-256), Web Worker isolation with cooperative cancellation, OPFS resumable part caching under a configurable memory budget, and atomic `FileSystemWritableFileStream` commits.
- **Deploy patches on any static host**: `web/route.py` turns `old/` + `new/` directories into a self-contained static route (split parts, `slick-hdiff-route/v2` manifest, JS/TS runtime, `hpatch.wasm`, and license notices) ready for R2, S3, GitHub Pages, or any CDN.
- **In-process native diff & apply (Rust + Python)**: No external `hdiffz`/`hpatchz` executables required. Releases the Python GIL during native diff/apply and enforces explicit output and cache bounds.
- **Verified at every stage**: Pre-flight source SHA-256 verification, per-part hash authentication on download, and single-pass streaming output verification before atomic rename/close.
- **Declarative binary edit engine (`slick-patch-edit`)**: Atomic, pre-checked in-place binary edits with byte/regex gates, typed integer writes, append-and-repoint without shifting, checksum repair, dry-run reports, and revert-script generation.
- **Battle-tested across runtimes**: Verified across Rust (`cargo test` + `clippy`), Python (`pytest`), Node.js, TypeScript (`tsc`), isolated npm archive installs, and real Chromium + Firefox Web Worker / OPFS Playwright E2E tests.

---

## Quickstarts

### 1. Build a Static Web Patch Route

Generate a self-contained static directory containing compressed split diffs, the `slick-hdiff-route/v2` manifest, `slick-patch.js`, `hpatch.wasm`, and required license notices:

```sh
python web/route.py --old ./v1-dir --new ./v2-dir --out ./route
```

Serve `./route` from any static file server or CDN.

### 2. Apply a Patch in the Browser (or Node.js)

```js
import { createPatcher, applyRouteFile, applyRouteFileToWritable } from "slick-patcher";

const patcher = await createPatcher(); // auto-resolves packaged or adjacent hpatch.wasm

// In-memory or bounded streaming apply (verifies source, diff parts, and final output SHA-256):
const patchedBytes = await applyRouteFile(patcher, manifestEntry, {
  baseUrl: "https://cdn.example/route",
  oldBytes,
});

// Multi-GB streaming directly to a FileSystemWritableFileStream via OPFS staging:
await applyRouteFileToWritable(patcher, manifestEntry, writable, {
  baseUrl: "https://cdn.example/route",
  oldReader,
  memoryBudgetBytes: 64 * 1024 * 1024,
  resume: true,
  signal: abortController.signal,
});
```

For non-blocking UI updates, use the Web Worker client (`slick-patcher/worker`):

```js
import { applyRouteFileInWorker } from "slick-patcher/worker";

await applyRouteFileInWorker(manifestEntry, {
  baseUrl: "https://cdn.example/route",
  oldFile,
  outputFile,
  onProgress: ({ stage, bytes, total }) => updateProgressBar(stage, bytes, total),
  signal: abortController.signal,
});
```

### 3. Create & Apply Patches in Python (In-Process)

```python
from slick_patch import make_hdiff, apply_hdiff

patch = make_hdiff(reference_bytes, target_bytes, level=22)
rebuilt = apply_hdiff(
    reference_bytes,
    patch,
    len(target_bytes),
    max_output_bytes=128 * 1024 * 1024,
    max_cache_bytes=64 * 1024 * 1024,
)
assert rebuilt == target_bytes
```

### 4. Create & Apply Patches in Rust

```rust
use slick_patch::hdiff::{apply_hdiff_bounded, make_hdiff};

let patch = make_hdiff(&reference, &target, 22)?;
let rebuilt = apply_hdiff_bounded(
    &reference,
    &patch,
    target.len(),
    128 * 1024 * 1024, // max_output_bytes
    64 * 1024 * 1024,  // max_cache_bytes
)?;
assert_eq!(rebuilt, target);
```

---

## Architecture & Workspace Layout

| Path | Role |
|---|---|
| `web/` | Zero-dependency ES module runtime (`slick-patch.js`, `worker-client.js`, `patch-worker.js`, TypeScript `.d.ts`), static route packager (`route.py`), freestanding WASM applier (`hpatch/`), Node tests, and Chromium/Firefox Playwright E2E suite (`browser/`). See [web/README.md](web/README.md). |
| `crates/slick-patch` | Core Rust library: in-process HDiffPatch+zstd (`hdiff`, default `native` feature), streaming segment rebuild engine (`apply`), memory-mapped planner (`plan`), manifest validation (`manifest`), zstd delta codec (`codec`), and hardware-accelerated SHA-256 (`hash`). |
| `crates/slick-patch-edit` | Verified in-place binary edit script executor (`slick-edit-script/v1`): byte/regex gates, typed integer writes, append-and-repoint, bounded regions, checksum repair, atomic apply, dry-run reporting, and revert-script generation. |
| `crates/slick-patch-py` + `python/slick_patch` | PyO3 Python bindings (`make_hdiff`, `apply_hdiff`, `make_patch`, `apply_patch`, `make_standalone`, `plan_files`, `reconstruct`, `sha256_file`, `edit_dry_run`, `edit_apply`), built with Maturin. |
| `crates/slick-patch-wasm` | Portable + SIMD Rust WASM codec (`sp_*` ABI) for legacy `slick-patch-set/v1` frames (bounded zstd decode + incremental SHA-256). |
| `third_party/` | Pinned HDiffPatch `v5.1.3` + Zstandard `v1.5.7` sources with locale-independent SHA-256 verification (`VERSIONS`, `build.sh`). |
| `bench/` | Standardized benchmark harness comparing v1 zstd segments vs HDiffPatch (`-SD-22`). See [bench/README.md](bench/README.md). |
| `tools/` | Native crate self-contained packaging helper (`package_native.py`). |

---

## Key Engineering Guarantees

- **Single-pass streaming verification**: Native and browser streaming paths hash decoded bytes on the fly as they are written — no full-output buffer and no second read pass.
- **Atomic output staging**: Native rebuilds write to `out.partial` and rename only after the final SHA-256 matches; browser writable adapters stage in OPFS and abort/clean up on any failure or mid-write cancellation.
- **Hostile-input & traversal protection**: Patch locators reject absolute paths and `..` traversal before fetch/open. Explicit `max_output_bytes`, `max_cache_bytes`, `max_segment_bytes`, and `max_window_bytes` caps bound allocation on untrusted manifests.
- **Hardware SHA-256**: Uses SHA-NI on x86_64 and NEON via `sha2`'s `asm` feature (~580 MiB/s accelerated vs ~250 MiB/s portable on desktop x86_64); browser streaming hashing switches automatically to WASM incremental SHA-256 above 64 MiB to avoid copy overhead.
- **Parallel native segment decode**: Legacy v1 native apply decodes segments in bounded parallel batches while keeping writes, progress reporting, and single-pass hashing strictly sequential.
- **Decode-equivalence parity**: Suites verify byte-exact reconstruction and manifest/planner contracts across libzstd versions rather than fragile compressed-byte identity.

### Caller Contracts

- **Authenticate raw inputs**: Low-level `apply_hdiff` / `apply_patch` APIs do not verify the source or target hash on their own; always verify hashes or use the route/manifest layers (`applyRouteFile`, `apply_segments`) which enforce SHA-256 checks automatically.
- **Fail-stop Rust panic policy**: The workspace compiles with `panic = "abort"`. Public APIs validate untrusted input and return structured errors; callers facing untrusted manifests should set explicit size/cache caps.

---

## Declarative Edit Scripts (`slick-patch-edit`)

For small, surgical binary patches (executable tweaks, metadata repointing, save/table edits), `slick-patch-edit` executes versioned `slick-edit-script/v1` JSON scripts atomically:

- **Gates**: `expect` (exact bytes), `expect_pattern` (full-match regex)
- **Writes**: `write` (expected-gated bytes), `write_int` (typed fields with optional pre-check), `append` (EOF growth binding an ID), `truncate` (shrink only)
- **Regions**: `begin_region` / `end_region` bounds with pairwise disjointness enforced across all stored ranges
- **Integrity**: `checksum` recompute, store, and re-verify
- **Relocation**: `appendoffset` values (`appends[id] - minus`) for repointing table entries to appended data

`dry_run` inspects every op without modifying bytes; `apply` is atomic and returns the patched buffer, per-op report, and a revert script (for all reversible ops).

---

## Build & Test

```sh
# 1. Build vendored native tools and browser WASM artifacts
bash third_party/build.sh              # hdiffz / hpatchz (zstd-only)
bash web/hpatch/build.sh               # dist/hpatch.wasm
bash crates/slick-patch-wasm/build.sh  # dist/codec{,-simd}.wasm

# 2. Rust tests & lints
cargo test --workspace --exclude slick-patch-py
cargo clippy --workspace --exclude slick-patch-py --all-targets -- -D warnings

# 3. Python bindings & tests
uv venv
uv pip install --python .venv/bin/python maturin pytest
VIRTUAL_ENV=$PWD/.venv PATH=$PWD/.venv/bin:$PATH maturin develop --release
.venv/bin/python -m pytest python/tests/

# 4. Web / Node / TypeScript / Packaging / Browser E2E
npm ci
npm run build                          # hpatch.wasm + dist/release.json checksums
npm test                               # Node unit + route E2E tests
npm run test:types                     # TypeScript declaration check
npm run test:package                   # isolated install of packed npm archive
npx playwright install chromium firefox
npm run test:browser                   # real Web Workers + OPFS in Chromium & Firefox
```

Optional benchmarks:

```sh
.venv/bin/python bench/bench.py --quick
cargo run -p slick-patch --example hash_throughput --release -- 512
```

---

## Packaging & Distribution

- **NPM archive**: `npm pack --pack-destination dist` produces `slick-patcher-0.2.0.tgz` containing JS, TypeScript declarations, worker client, `hpatch.wasm`, `dist/release.json` artifact checksums, and license notices.
- **Python wheels & sdist**: `.venv/bin/maturin build --release -i .venv/bin/python` and `.venv/bin/maturin sdist -o dist`. Installed wheels require no external HDiff executables.
- **Self-contained Rust crate**: `.venv/bin/python tools/package_native.py` stages pinned vendor sources, verifies the standalone package, and outputs `dist/slick-patch-0.2.0.crate`.

---

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option. Third-party attributions for vendored HDiffPatch (`v5.1.3`, MIT) and Zstandard (`v1.5.7`, BSD) are included in [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES).
