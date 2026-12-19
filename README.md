# slick-patcher

Web patch toolchain: plan hdiff routes, serve them over HTTP, apply
them anywhere. New patches default to hdiff (vendored, pinned); the v1
zstd `--patch-from` stack stays frozen for legacy routes. The
`slick-hdiff-route/v2` manifest plus `slick-patch.js` is the whole
client contract: fetch old + diff parts, hash-check everything, apply
(in memory or streaming), re-check.

## Layout

- `third_party/` — pinned hdiff v5.1.3 + zstd v1.5.7 sources
  (`VERSIONS` records the pins). `build.sh` produces `hdiffz`/`hpatchz`
  with zstd-only plugins; every bench number traces to this build.
- `web/` — shareable web helpers, no toolchain. `slick-patch.js` (the
  applier module: `createPatcher` + `applyRouteFile`), `route.py` (old
  dir + new dir → servable route dir), `hpatch/` (freestanding wasm
  applier: HPatch core + zstd decoder + streaming SHA-256, 8 exports),
  `test.mjs` + `e2e.test.mjs` (node tests). See `web/README.md`.
- `dist/` — built browser artifacts: `hpatch.wasm` (hdiff applier),
  `codec.wasm` / `codec-simd.wasm` (v1 zstd+sha codec).
- `bench/` — standardized v1-vs-hdiff benchmark (schema 3). Release
  builds only, every number persisted to `results.json` + `SUMMARY.md`.
  Every case also measures the shipped route config (-SD-22).
- `crates/slick-patch` — core library. Native `hdiff` provides in-process
  HDiff generation/apply; the v1 APIs stay compatible. `codec` (delta
  make/apply), `plan` (measured segmentation), `manifest`
  (`slick-patch-set/v1` model + validation), `apply` (streaming
  rebuild engine), `hash` (SHA-256 helpers). The `native` feature
  (default) enables encoding and file I/O.
- `crates/slick-patch-wasm` — browser codec ABI (`sp_*`) for v1
  frames: bounded zstd decode + incremental SHA-256. Allocation
  pairs use matched layouts, so `sp_free` with the original pair is
  sound. `build.sh` produces portable + SIMD builds under `dist/`.
- `crates/slick-patch-py` + `python/slick_patch` — Python bindings
  (`make_hdiff`, `apply_hdiff`, `make_patch`, `apply_patch`, `make_standalone`, `plan_files`,
  `reconstruct`, `sha256_file`, `edit_dry_run`, `edit_apply`), built
  with maturin.
- `crates/slick-patch-edit` — verified in-place edit scripts
  (`slick-edit-script/v1`): the shared executor behind native ARM
  patches, IL2CPP metadata repointing, executable text, and save
  edits. Locators stay project-side; gating, execution, checksum
  repair, and revert generation live here.

Container logic (archive/container member extraction and disc image handling)
and the transaction/undo layer stay in downstream consumers.

## Build and test

```sh
bash third_party/build.sh       # hdiffz/hpatchz (zstd-only)
bash web/hpatch/build.sh        # dist/hpatch.wasm
bash crates/slick-patch-wasm/build.sh  # dist/codec{,-simd}.wasm

cargo test --workspace          # Rust: codec, planner, manifest, WASM ABI
cargo clippy --workspace --all-targets   # must stay clean

uv venv
uv pip install --python .venv/bin/python maturin pytest
VIRTUAL_ENV=$PWD/.venv PATH=$PWD/.venv/bin:$PATH maturin develop --release
.venv/bin/python -m pytest python/tests/  # Python bindings
.venv/bin/python bench/bench.py --quick   # v1-vs-hdiff smoke

npm ci
npm run build                  # matching WASM + release checksum manifest
npm test                       # JS applier + round-trip proof
npm run test:types
npm run test:package            # isolated install of the actual archive
npx playwright install chromium firefox
npm run test:browser            # real Workers and OPFS in both engines
```

Hash throughput probe (not a gate):

```sh
cargo run -p slick-patch --example hash_throughput --release -- 512
```

## Ported apply pathways

From mobile browser benchmark measurements:

- **Hardware SHA-256.** x86_64 already used SHA-NI intrinsics with no
  feature flag; the `sha2` `asm` feature additionally enables the ARM
  NEON backend and a faster x86 fallback for machines without SHA-NI.
  Measured here: ~580 MiB/s accelerated vs ~250 MiB/s portable.
- **Single-pass hashing.** `apply::apply_segments` streams decoded bytes
  to the writer and the hasher together, and the final gate compares
  that digest — no full-output buffer, no second read.
- **Optional per-op hashes, mandatory final hash.** Sets carry
  per-segment output hashes (`out_sha256`) or not; the target hash is
  always required. `copy_range` accepts an optional running digest so
  callers can skip per-copy hashing when the final digest covers the
  full output.
- **Measured defaults.** 16 MiB copy chunks and a 1 MiB writer buffer
  were tuned against mobile Blob I/O; retune per platform for native
  filesystems.
- **In-process reconstruction.** `slick_patch.reconstruct` replaces
  generator verify loops that spawn one `zstd` subprocess per segment.
- **Memory-mapped planning.** `plan::plan_files` maps both inputs
  instead of reading them whole; the files must be stable for the call.
- **Parallel segment decode.** Native apply decodes segments in
  bounded batches across threads (each with its own reference handle)
  while writing stays sequential, so progress, error precedence, and
  the single-pass proof are unchanged. Segment dicts serialize in
  stable key order for reproducible plans.

Deliberately not ported: pipelined reads (hides browser slicing
latency; OS readahead covers sequential native reads) and container-specific
central-directory quick probes (which belong in container-aware consumers).

## Parity policy

The suites prove **decode-equivalence and decision-equivalence**, not
byte-identical compressed output across libzstd versions:

- Frames this library encodes decode under the reference `zstd` CLI and
  vice versa (`tests/codec.rs`, skipped when `zstd` is not on `PATH`).
- Planned geometry reconstructs byte-exact output, tiles with no gap or
  overlap, and honors budget accounting (`tests/plan.rs`).
- `choose()` keeps its contract: smallest patch within budget, ties toward
  the smaller peak, smallest peak when nothing fits, never whole-file by
  default in that case.
- Manifests that do not tile exactly, or carry an unknown schema/format,
  are refused before any decode (`tests/manifest.rs`).

Compressed bytes for the same input may still differ from external CLI
tools (CLI flags vs in-process parameters, libzstd versions).
Migration must re-verify reconstruction hashes, never compare patch bytes.

## Contracts callers must honor

- **Hash the reference first.** Applying a delta does not verify its
  source: a wrong source of the right length yields wrong bytes with
  success. Nothing in this library can detect it.
- **The WASM output buffer is exactly the expected length**, and the
  host must free every `sp_alloc` pair with its original length.
- **Rust panics abort the host** (workspace `panic = "abort"`), including
  through the Python bindings. Internal invariants fail stop, not soft.
  Public APIs are total over hostile input (tolerance, levels, buffer
  sizes, locators) so logic panics stay unreachable from bad data; the
  residual abort path is allocation failure on hostile manifest lengths,
  which callers facing untrusted sets bound with
  `ApplyOptions::{max_segment_bytes, max_window_bytes}`.
- **Rebuilds are staged.** `apply_segments` writes `out.partial` and
  renames over `out` only after the final hash proves the bytes; a
  failure — including a failed rename — removes the staging file. The
  reference is hashed and read through one handle, and the final hash
  comes from the single streaming pass, not a second read.
- **Patch locators cannot escape their directory lexically.** Absolute
  paths and `..` are refused at resolve time. Symlinks inside the
  directory are followed by the OS, which is safe because blob bytes
  are hash-authenticated before use.

## Edit scripts

Four tools, one machine. Each reads a file whole, verifies what is there,
writes bounded changes, repairs integrity, and reports — so the script
format carries exactly those ops:

- gates: `expect` (bytes), `expect_pattern` (full-match regex);
- writes: `write` (expected-gated bytes), `write_int` (typed fields,
  optional pre-check), `append` (EOF growth binding an id),
  `truncate` (shrink only);
- structure: `begin_region`/`end_region` bounds (code caves), pairwise
  disjointness enforced on all stored ranges;
- integrity: `checksum` (recompute, store, and re-verify);
- values: literals or `appendoffset` references (`appends[id] - minus`)
  for repointing table entries at appended bytes.

`dry_run` reports each op as satisfied/will-apply/no-op/refused without
touching anything; `apply` is atomic (refusal discards the working copy)
and returns the patched bytes, a report, and a revert script. Revert is
per-op `restore`/`leave` metadata, never an automatic inverse; a
hand-written `truncate` is the one un-revertible op (dropped bytes are
unrecoverable) and records nothing. Golden parity tests exercise every
edit-script shape (word triples, append-and-repoint, typed checksum
repair, bounded regions, and revert round-trips) with self-contained
synthetic fixtures.

## Migration notes

- New routes: `.venv/bin/python web/route.py --old A --new B --out route/` plans
  single-compressed hdiff diffs (in-process, zstd level 22) + a
  `slick-hdiff-route/v2` manifest; clients apply with `slick-patch.js`
  (`dist/hpatch.wasm` rides along in the route dir).
- Legacy v1 routes keep serving untouched: `plan_files`/`reconstruct`
  and the `sp_*` codec stay frozen for them. `verify_reconstruction`
  subprocess loops → one `slick_patch.reconstruct` call per file.
- Container logic (archive/container member resolution and disc image
  handling) and the transaction/undo layer stay in downstream consumers;
  this repo plans files and verifies bytes, while consumers resolve
  members.

## HDiff APIs and versioned distribution (0.2.0)

Python uses the vendored native engine directly; no executable discovery:

```python
from slick_patch import make_hdiff, apply_hdiff
patch = make_hdiff(reference, target, level=22)
rebuilt = apply_hdiff(reference, patch, len(target),
                      max_output_bytes=128 * 1024 * 1024,
                      max_cache_bytes=64 * 1024 * 1024)
assert rebuilt == target
```

Rust exposes `slick_patch::hdiff::{make_hdiff, apply_hdiff,
apply_hdiff_bounded}` with the `native` feature. These APIs read/write
HDIFFSF20 with zstd, including additions and empty output. The browser also
reads classic HDiff formats. Expected source/output lengths are checked
before output allocation; cache limits bound the HPatch cache and zstd
window individually, rather than total process memory. Raw APIs require
caller-authenticated inputs and final hash verification. Python releases
the GIL during native generation and apply; decoder state is per call.

`npm pack --pack-destination dist` builds `slick-patcher-0.2.0.tgz` with JS,
TypeScript declarations, the worker client, WASM, license notices, and
`dist/release.json` recording hashes of the matched artifacts. Install that
archive or pin a published version. `createPatcher()` resolves its packaged
`../dist/hpatch.wasm` (or adjacent `./hpatch.wasm` in standalone route
bundles) automatically in Node and browsers; bundlers that relocate assets
can pass `wasmUrl` explicitly.

Build Python wheels with `.venv/bin/maturin build --release -i .venv/bin/python`; build the source
archive with `.venv/bin/maturin sdist -o dist`. The source archive includes
native HDiff sources and required zstd headers. Building needs a C/C++
compiler and Rust, but installed wheels need no HDiff executables. These
commands create local artifacts; registry publication is a separate step.

For a self-contained Rust archive, run
`.venv/bin/python tools/package_native.py`. It copies pinned sources into an
ignored staging directory, packages and verifies the standalone crate, and
places `slick-patch-0.2.0.crate` in `dist/`. Registry consumers receive the
native bridge and vendor sources together.
