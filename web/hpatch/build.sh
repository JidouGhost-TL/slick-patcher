#!/usr/bin/env bash
# Build the freestanding hpatch wasm applier: HPatch core + zstd decoder +
# in-module SHA-256, behind an 8-export C ABI (mem fast path +
# streaming patch + streaming hash). No libc; three env imports back
# the stream path (old_read/diff_read/out_write) and the mem path
# never calls them.
#
# Memory: linear memory starts small and grows on demand to a 2 GiB cap,
# which bounds mem-path files to well under that (old + diff + new plus
# the zstd window live together). Hosts granting less fail loud at
# growth time (NULL from hp_alloc), never with wrong bytes. The stream
# path holds ~1 MB + the zstd window however large the files.
# Stack is pinned at 1 MiB: wasm has no guard pages, so this must not
# float on toolchain defaults. HPatch builds single-threaded
# (-D_IS_USED_MULTITHREAD=0): the MT wrappers would otherwise drag in
# libParallel's C++ thread backend, which has no freestanding build.
# threadNum=1 takes the same single-threaded branches natively.
# Bytes are NOT pinned: clang/lld versions change codegen, so never
# hash-pin dist/hpatch.wasm without pinning the toolchain too.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
dir="$root/web/hpatch"
out="$root/dist/hpatch.wasm"
mkdir -p "$root/dist"

run_clang() {
  clang --target=wasm32-unknown-unknown -ffreestanding -nostdlib -O3 \
    -DNDEBUG \
    -D_IS_USED_MULTITHREAD=0 \
    -include "$dir/fake_libc/errno.h" \
    -I"$dir/fake_libc" \
    -I"$root/third_party/hdiff" \
    -I"$root/third_party/zstd/lib" \
    "$@" \
    -Wl,--no-entry \
    -Wl,--export-memory \
    -Wl,--export=hp_alloc \
    -Wl,--export=hp_reset \
    -Wl,--export=hp_new_size \
    -Wl,--export=hp_apply \
    -Wl,--export=hp_stream_patch \
    -Wl,--export=hp_sha_reset \
    -Wl,--export=hp_sha_update \
    -Wl,--export=hp_sha_sum \
    -Wl,--max-memory=2147483648 \
    -Wl,-z,stack-size=1048576 \
    -o "$out" \
    "$dir/api.c" \
    "$dir/shim.c" \
    "$root/third_party/hdiff/libHDiffPatch/HPatch/patch.c" \
    "$root/third_party/zstd/zstddeclib.c"
}

# clang shells out to `wasm-ld`; rustc ships lld as rust-lld, so borrow it
# when no system wasm-ld exists. Symlinks live in TMPDIR, not the tree.
if command -v wasm-ld >/dev/null 2>&1; then
  run_clang
else
  command -v rustc >/dev/null 2>&1 || {
    echo "need wasm-ld or rustc (for rust-lld) to link" >&2
    exit 1
  }
  host="$(rustc -vV | sed -n 's/^host: //p')"
  rustlld="$(rustc --print sysroot)/lib/rustlib/$host/bin/rust-lld"
  [ -x "$rustlld" ] || {
    echo "rust-lld not executable at $rustlld" >&2
    exit 1
  }
  bindir="${TMPDIR:-/tmp}/slick-hpatch-ld"
  mkdir -p "$bindir"
  ln -sf "$rustlld" "$bindir/wasm-ld"
  ln -sf "$rustlld" "$bindir/wasm-ld-19"
  run_clang "-B$bindir"
fi
printf 'hpatch wasm ready: %s\n' "$out"
