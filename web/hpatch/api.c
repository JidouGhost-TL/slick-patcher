// Freestanding hpatch applier for wasm32: a mem fast path plus a
// streaming path for files that dwarf linear memory.
//
// Mem path (small files): hp_reset(), hp_alloc() the three buffers,
// hp_new_size() to size the output, hp_apply(), copy the output out.
// Reads classic compressed diffs (HDIFF12/13) and single-compressed
// diffs (HDIFFSF20, hdiffz -SD). newDataSize above 2GiB-1 refuses
// with HP_TOO_BIG: the link caps memory at 2GiB, and the (size_t)-1
// error sentinel must stay unrepresentable as a size.
//
// Stream path (large files): hp_stream_patch() drives the lib's
// stream patchers over JS-backed callbacks: random-read old, pread
// diff (-SD reads it sequentially, but pread covers every pattern),
// sequential-write out. wasm-side memory stays O(1 MB + zstd window)
// however large the files. Sizes and offsets cross the boundary as
// f64 — exact integers below 2^53, no BigInt marshalling. Only the
// stream path uses the imports; the mem path never calls them.
//
// No libc: allocation is a growable bump pool (shim.c) shared by the
// JS-visible buffers, the stream temp caches, and the zstd plugin's
// malloc/free, all discarded by the next hp_reset(). Serial use only.
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define _CompressPlugin_zstd
#include "decompress_plugin_demo.h"
#include "libHDiffPatch/HPatch/patch.h"

// JS sees these as negative (wasm i32 returns are signed).
#define HP_BAD_DIFF ((size_t)-1)
#define HP_TOO_BIG ((size_t)-2)

// Largest single callback transfer: 1 GiB keeps (int32_t) casts safe
// while never binding real callers (patch.c reads cache-sized runs).
#define HP_MAX_XFER 0x40000000u
// Stream temp beyond stepMemSize, for old-data preloading: fewer JS
// round-trips. 1 MB keeps the streaming path in the ~10 MB class.
#define HP_IO_CACHE (1u << 20)
// Doubles stop being exact integers at 2^53.
#define HP_F64_MAXINT 9007199254740992.0

extern void hp_reset(void);
extern void* hp_malloc(size_t size);

// JS callbacks (env imports). Reads must deliver exactly `len` bytes
// or return -1; writes return 0 on success, -1 on failure.
__attribute__((import_module("env"), import_name("old_read"))) int32_t
js_old_read(double offset, int32_t len, uint8_t* out);
__attribute__((import_module("env"), import_name("diff_read"))) int32_t
js_diff_read(double offset, int32_t len, uint8_t* out);
__attribute__((import_module("env"), import_name("out_write"))) int32_t
js_out_write(const uint8_t* ptr, int32_t len);

static int as_u64(double v, hpatch_StreamPos_t* out) {
    if (!(v >= 0) || v >= HP_F64_MAXINT ||
        v != (double)(hpatch_StreamPos_t)v) {
        return 0;
    }
    *out = (hpatch_StreamPos_t)v;
    return 1;
}

typedef struct {
    hpatch_StreamPos_t size;
    int is_diff;
} js_src;

static hpatch_BOOL js_read(const hpatch_TStreamInput* s,
                           hpatch_StreamPos_t pos, unsigned char* out,
                           unsigned char* out_end) {
    const js_src* src = (const js_src*)s->streamImport;
    hpatch_StreamPos_t want = (hpatch_StreamPos_t)(out_end - out);
    if (want > HP_MAX_XFER || pos > src->size || want > src->size - pos) {
        return hpatch_FALSE;
    }
    if (want == 0) {
        return hpatch_TRUE;
    }
    int32_t got = src->is_diff ? js_diff_read((double)pos, (int32_t)want, out)
                               : js_old_read((double)pos, (int32_t)want, out);
    return (got >= 0 && (hpatch_StreamPos_t)got == want) ? hpatch_TRUE
                                                         : hpatch_FALSE;
}

typedef struct {
    hpatch_StreamPos_t size;
    hpatch_StreamPos_t total;
    int failed;
} js_dst;

static hpatch_BOOL js_write(const hpatch_TStreamOutput* s,
                            hpatch_StreamPos_t write_pos,
                            const unsigned char* data,
                            const unsigned char* data_end) {
    js_dst* dst = (js_dst*)s->streamImport;
    hpatch_StreamPos_t want = (hpatch_StreamPos_t)(data_end - data);
    // Both stream patchers promise sequential output; the position
    // argument lets us enforce it instead of trusting it.
    if (dst->failed || write_pos != dst->total || want > HP_MAX_XFER ||
        want > dst->size - dst->total) {
        return hpatch_FALSE;
    }
    if (want == 0) {
        return hpatch_TRUE;
    }
    if (js_out_write(data, (int32_t)want) != 0) {
        dst->failed = 1;
        return hpatch_FALSE;
    }
    dst->total += want;
    return hpatch_TRUE;
}

// NULL plugin when the diff holds no compressed data, zstd when it
// does and says so, failure for anything else. A non-zstd diff fails
// here with its type on record, never as a late decode error.
static int pick_plugin(const char* type, int has_compressed,
                       hpatch_TDecompress** out) {
    if (!has_compressed) {
        *out = 0;
        return 1;
    }
    if (strcmp(type, "zstd") != 0) {
        return 0;
    }
    *out = (hpatch_TDecompress*)&zstdDecompressPlugin;
    return 1;
}

static hpatch_BOOL ss_on_diff_info(sspatch_listener_t* listener,
                                   const hpatch_singleCompressedDiffInfo* info,
                                   hpatch_TDecompress** plugin,
                                   unsigned char** cache,
                                   unsigned char** cache_end) {
    (void)listener;
    if (!pick_plugin(info->compressType, info->compressedSize > 0, plugin)) {
        return hpatch_FALSE;
    }
    if (info->stepMemSize > HP_MAX_XFER) {
        return hpatch_FALSE;
    }
    size_t need = (size_t)info->stepMemSize + HP_IO_CACHE;
    unsigned char* p = (unsigned char*)hp_malloc(need);
    if (!p) {
        return hpatch_FALSE;
    }
    *cache = p;
    *cache_end = p + need;
    return hpatch_TRUE;
}

static int is_sd(const uint8_t* diff, size_t len) {
    return len >= 9 && memcmp(diff, "HDIFFSF20", 9) == 0;
}

// WASM export: allocate `size` bytes of linear memory (16-aligned), or
// null when the module cannot grow. JS refreshes its views after every
// call: growth detaches ArrayBuffers.
uint8_t* hp_alloc(size_t size) {
    return (uint8_t*)hp_malloc(size);
}

// ---- Streaming SHA-256 in-module ----
// The streaming path hashes without holding full files; doing it here
// (~360 MB/s measured, scalar wasm) instead of JS (~270 MB/s) takes
// about a quarter off large-file hashing time. Serial singleton like
// the bump pool: reset, update*, sum. sum() ends the hash (it
// finalizes the live state); reset before the next one.
static const uint32_t SHA256_K[64] = {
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
};

static uint32_t sha_h[8];
static uint8_t sha_buf[64];
static size_t sha_buf_len = 0;
static uint64_t sha_total = 0;

#define SHA_ROTR(x, n) (((x) >> (n)) | ((x) << (32 - (n))))

static void sha_block(const uint8_t* p) {
    // Rotating 16-word schedule fused into the rounds: a quarter of
    // the stack traffic of the textbook two-loop form, which matters
    // in scalar wasm. Slot (i-15)&15 is read in round i and recycled
    // in round i+1, so nothing is clobbered live.
    uint32_t w[16];
    int i;
    uint32_t a, b, c, d, e, f, g, h;
    for (i = 0; i < 16; i++) {
        w[i] = ((uint32_t)p[i * 4] << 24) | ((uint32_t)p[i * 4 + 1] << 16) |
               ((uint32_t)p[i * 4 + 2] << 8) | p[i * 4 + 3];
    }
    a = sha_h[0];
    b = sha_h[1];
    c = sha_h[2];
    d = sha_h[3];
    e = sha_h[4];
    f = sha_h[5];
    g = sha_h[6];
    h = sha_h[7];
    for (i = 0; i < 64; i++) {
        uint32_t wi;
        if (i < 16) {
            wi = w[i];
        } else {
            uint32_t v15 = w[(i - 15) & 15];
            uint32_t v2 = w[(i - 2) & 15];
            uint32_t s0 =
                SHA_ROTR(v15, 7) ^ SHA_ROTR(v15, 18) ^ (v15 >> 3);
            uint32_t s1 = SHA_ROTR(v2, 17) ^ SHA_ROTR(v2, 19) ^ (v2 >> 10);
            wi = w[(i - 16) & 15] + s0 + w[(i - 7) & 15] + s1;
            w[i & 15] = wi;
        }
        {
            uint32_t S1 = SHA_ROTR(e, 6) ^ SHA_ROTR(e, 11) ^ SHA_ROTR(e, 25);
            uint32_t ch = (e & f) ^ (~e & g);
            uint32_t t1 = h + S1 + ch + SHA256_K[i] + wi;
            uint32_t S0 = SHA_ROTR(a, 2) ^ SHA_ROTR(a, 13) ^ SHA_ROTR(a, 22);
            uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
            uint32_t t2 = S0 + maj;
            h = g;
            g = f;
            f = e;
            e = d + t1;
            d = c;
            c = b;
            b = a;
            a = t1 + t2;
        }
    }
    sha_h[0] += a;
    sha_h[1] += b;
    sha_h[2] += c;
    sha_h[3] += d;
    sha_h[4] += e;
    sha_h[5] += f;
    sha_h[6] += g;
    sha_h[7] += h;
}

static void sha_feed(const uint8_t* data, size_t len) {
    // Fill a partial block first, then hash whole blocks straight out
    // of the input: the shim memcpy is a byte loop in another object,
    // so routing bulk data through the 64-byte buffer halves speed.
    if (sha_buf_len > 0) {
        size_t take = 64 - sha_buf_len;
        if (take > len) {
            take = len;
        }
        memcpy(sha_buf + sha_buf_len, data, take);
        sha_buf_len += take;
        data += take;
        len -= take;
        if (sha_buf_len < 64) {
            return;
        }
        sha_block(sha_buf);
        sha_buf_len = 0;
    }
    while (len >= 64) {
        sha_block(data);
        data += 64;
        len -= 64;
    }
    if (len > 0) {
        memcpy(sha_buf, data, len);
        sha_buf_len = len;
    }
}

// WASM export: start a streaming hash.
void hp_sha_reset(void) {
    sha_h[0] = 0x6a09e667;
    sha_h[1] = 0xbb67ae85;
    sha_h[2] = 0x3c6ef372;
    sha_h[3] = 0xa54ff53a;
    sha_h[4] = 0x510e527f;
    sha_h[5] = 0x9b05688c;
    sha_h[6] = 0x1f83d9ab;
    sha_h[7] = 0x5be0cd19;
    sha_buf_len = 0;
    sha_total = 0;
}

// WASM export: absorb `len` bytes at `data`. Returns 1, or 0 for a
// null pointer with a nonzero length. Out-of-range pointers trap in
// the load itself: loud, never a wrong hash.
int hp_sha_update(const uint8_t* data, size_t len) {
    if (len > 0 && data == 0) {
        return 0;
    }
    sha_total += len;
    sha_feed(data, len);
    return 1;
}

// WASM export: finish the hash into 32 bytes at `out32`. Ends the
// hash: reset before starting the next one.
int hp_sha_sum(uint8_t* out32) {
    uint64_t bits;
    uint8_t pad[64] = {0x80};
    size_t first;
    uint8_t lenb[8];
    int i;
    if (out32 == 0) {
        return 0;
    }
    bits = sha_total * 8;
    first = (sha_buf_len < 56) ? (56 - sha_buf_len) : (120 - sha_buf_len);
    sha_feed(pad, first);
    for (i = 0; i < 8; i++) {
        lenb[i] = (uint8_t)(bits >> (56 - 8 * i));
    }
    sha_feed(lenb, 8);
    for (i = 0; i < 8; i++) {
        out32[i * 4] = (uint8_t)(sha_h[i] >> 24);
        out32[i * 4 + 1] = (uint8_t)(sha_h[i] >> 16);
        out32[i * 4 + 2] = (uint8_t)(sha_h[i] >> 8);
        out32[i * 4 + 3] = (uint8_t)sha_h[i];
    }
    return 1;
}

// WASM export: expected output bytes for `diff` — 0 is a legal empty
// output — HP_BAD_DIFF when the header is no readable hdiff patch,
// HP_TOO_BIG when the output exceeds the mem path (use the stream path).
size_t hp_new_size(const uint8_t* diff, size_t diff_len) {
    if (diff == 0) {
        return HP_BAD_DIFF;
    }
    hpatch_compressedDiffInfo classic;
    if (getCompressedDiffInfo_mem(&classic, diff, diff + diff_len)) {
        return classic.newDataSize > 0x7FFFFFFF
                   ? HP_TOO_BIG
                   : (size_t)classic.newDataSize;
    }
    hpatch_singleCompressedDiffInfo single;
    if (getSingleCompressedDiffInfo_mem(&single, diff, diff + diff_len)) {
        return single.newDataSize > 0x7FFFFFFF
                   ? HP_TOO_BIG
                   : (size_t)single.newDataSize;
    }
    return HP_BAD_DIFF;
}

// WASM export: patch `old` with `diff` into `out`. Returns 1 on success,
// 0 on any failure (bad diff, short output, unreadable streams).
// `out_len` must equal hp_new_size(diff) exactly; classic and -SD
// diffs dispatch on magic, single-threaded either way.
int hp_apply(const uint8_t* old, size_t old_len, const uint8_t* diff,
             size_t diff_len, uint8_t* out, size_t out_len) {
    if (old == 0 || diff == 0 || out == 0) {
        return 0;
    }
    size_t want = hp_new_size(diff, diff_len);
    if (want == HP_BAD_DIFF || want == HP_TOO_BIG || want != out_len) {
        return 0;
    }
    if (is_sd(diff, diff_len)) {
        sspatch_listener_t listener;
        listener.import = 0;
        listener.onDiffInfo = ss_on_diff_info;
        listener.onPatchFinish = 0;
        return patch_single_stream_mem(&listener, out, out + out_len, old,
                                       old + old_len, diff, diff + diff_len,
                                       0, 1)
                   ? 1
                   : 0;
    }
    hpatch_compressedDiffInfo info;
    if (!getCompressedDiffInfo_mem(&info, diff, diff + diff_len)) {
        return 0;
    }
    hpatch_TDecompress* plugin;
    if (!pick_plugin(info.compressType, info.compressedCount > 0, &plugin)) {
        return 0;
    }
    return patch_decompress_mem(out, out + out_len, old, old + old_len, diff,
                                diff + diff_len, plugin)
               ? 1
               : 0;
}

// WASM export: stream-apply a patch of `new_size` bytes from an old
// file of `old_size` and a diff of `diff_size`, pulling both through
// the env.old_read/env.diff_read imports and pushing output through
// env.out_write. Returns 1 iff the patcher accepted the streams and
// exactly `new_size` bytes were written. The caller must hp_reset()
// first (JS owns every reset, so it can track pool generations for
// its scratch buffers); the stream path owns no JS-visible buffers.
int hp_stream_patch(double old_size, double diff_size, double new_size) {
    hpatch_StreamPos_t os, ds, ns;
    if (!as_u64(old_size, &os) || !as_u64(diff_size, &ds) ||
        !as_u64(new_size, &ns)) {
        return 0;
    }
    js_src old_src = {os, 0};
    js_src diff_src = {ds, 1};
    js_dst dst = {ns, 0, 0};
    hpatch_TStreamInput old_s;
    old_s.streamImport = &old_src;
    old_s.streamSize = os;
    old_s.read = js_read;
    old_s._private_reserved = 0;
    hpatch_TStreamInput diff_s;
    diff_s.streamImport = &diff_src;
    diff_s.streamSize = ds;
    diff_s.read = js_read;
    diff_s._private_reserved = 0;
    hpatch_TStreamOutput out_s;
    out_s.streamImport = &dst;
    out_s.streamSize = ns;
    out_s.read_writed = 0;
    out_s.write = js_write;

    unsigned char magic[12];
    if (ds < 12 || !js_read(&diff_s, 0, magic, magic + 12)) {
        return 0;
    }
    int ok;
    if (memcmp(magic, "HDIFFSF20", 9) == 0) {
        hpatch_singleCompressedDiffInfo info;
        if (!getSingleCompressedDiffInfo(&info, &diff_s, 0)) {
            return 0;
        }
        if (info.newDataSize != ns || info.oldDataSize != os) {
            return 0;
        }
        sspatch_listener_t listener;
        listener.import = 0;
        listener.onDiffInfo = ss_on_diff_info;
        listener.onPatchFinish = 0;
        ok = patch_single_stream(&listener, &out_s, &old_s, &diff_s, 0, 0, 1);
    } else {
        hpatch_compressedDiffInfo info;
        if (!getCompressedDiffInfo(&info, &diff_s)) {
            return 0;
        }
        if (info.newDataSize != ns || info.oldDataSize != os) {
            return 0;
        }
        hpatch_TDecompress* plugin;
        if (!pick_plugin(info.compressType, info.compressedCount > 0,
                         &plugin)) {
            return 0;
        }
        size_t cache_len = HP_IO_CACHE + 2048;
        unsigned char* cache = (unsigned char*)hp_malloc(cache_len);
        if (!cache) {
            return 0;
        }
        ok = patch_decompress_with_cache(&out_s, &old_s, &diff_s, plugin,
                                         cache, cache + cache_len);
    }
    return (ok && !dst.failed && dst.total == ns) ? 1 : 0;
}
