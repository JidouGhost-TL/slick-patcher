#!/usr/bin/env bash
# Build the portable and SIMD `sp_*` codecs. Hosts load the SIMD build when
# the browser accepts it and fall back to portable otherwise; both decode
# identically, the SIMD build just hashes faster.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cargo build --release --target wasm32-unknown-unknown -p slick-patch-wasm
mkdir -p "$root/dist"
cp "$root/target/wasm32-unknown-unknown/release/slick_patch_wasm.wasm" \
  "$root/dist/codec.wasm"
env CARGO_TARGET_DIR="$root/target/simd" RUSTFLAGS="-C target-feature=+simd128" \
  cargo build --release --target wasm32-unknown-unknown -p slick-patch-wasm
cp "$root/target/simd/wasm32-unknown-unknown/release/slick_patch_wasm.wasm" \
  "$root/dist/codec-simd.wasm"
printf 'WASM codecs ready: %s, %s\n' \
  "$root/dist/codec.wasm" "$root/dist/codec-simd.wasm"
