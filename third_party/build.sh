#!/usr/bin/env bash
# Build the vendored hdiffz/hpatchz (zstd-only plugins) against the vendored
# zstd sources. Pinned versions live in third_party/VERSIONS.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

tree_hash() {
  find "$1" -type f ! -name '*.o' ! -name '*.a' ! -name 'hdiffz' \
    ! -name 'hpatchz' ! -name 'unit_test' | LC_ALL=C sort | xargs sha256sum |
    cut -d' ' -f1 | sha256sum | cut -d' ' -f1
}
want() { awk -v k="$1" '$1 == k { print $2 }' "$root/third_party/VERSIONS"; }
if [ "${SLICK_VENDOR_UNVERIFIED:-}" != "1" ]; then
  for tree in hdiff zstd; do
    if [ "$(tree_hash "$root/third_party/$tree")" != "$(want "$tree-tree-sha256")" ]; then
      echo "third_party/$tree differs from VERSIONS (re-vendor or recompute" >&2
      echo "the tree hash, or export SLICK_VENDOR_UNVERIFIED=1 to override)" >&2
      exit 1
    fi
  done
fi
cd "$root/third_party/hdiff"
make -j"$(nproc)" hdiffz hpatchz \
  DIR_DIFF=0 MT=1 LDEF=0 ZLIB=0 LZMA=0 ZSTD=1 \
  ZSTD_PATH="$root/third_party/zstd/lib" \
  BZIP2=0 BSD=0 VCD=0 MD5=0 XXH=0
make mostlyclean \
  DIR_DIFF=0 MT=1 LDEF=0 ZLIB=0 LZMA=0 ZSTD=1 \
  ZSTD_PATH="$root/third_party/zstd/lib" \
  BZIP2=0 BSD=0 VCD=0 MD5=0 XXH=0
printf 'hdiff tools ready: %s, %s\n' \
  "$root/third_party/hdiff/hdiffz" "$root/third_party/hdiff/hpatchz"
