// In-process bridge over pinned HDiffPatch. No exceptions cross the C ABI.
#include <cstdlib>
#include <cstdint>
#include "libHDiffPatch/HPatch/patch.h"
#include <cstring>
#include <vector>
#include <exception>
#include "libHDiffPatch/HDiff/diff.h"
#define _CompressPlugin_zstd
#include "compress_plugin_demo.h"
#include "decompress_plugin_demo.h"

static void message(char* error, size_t length, const char* text) {
    if (length) { std::strncpy(error, text, length - 1); error[length - 1] = 0; }
}
extern "C" int slick_hdiff_make(const unsigned char* old, size_t old_len,
    const unsigned char* target, size_t target_len, int level,
    unsigned char** data, size_t* length, char* error, size_t error_len) {
    try {
        static const unsigned char empty = 0;
        if (!old_len) old = &empty;
        if (!target_len) target = &empty;
        TCompressPlugin_zstd plugin = zstdCompressPlugin;
        plugin.compress_level = level;
        plugin.thread_num = 1;
        std::vector<unsigned char> diff;
        create_single_compressed_diff(target, target + target_len, old, old + old_len,
            diff, &plugin.base, kDefaultPatchStepMemSize, kMinSingleMatchScore_default, false, 1);
        *data = static_cast<unsigned char*>(std::malloc(diff.size()));
        if (!*data) throw std::bad_alloc();
        *length = diff.size();
        std::memcpy(*data, diff.data(), diff.size());
        return 1;
    } catch (const std::exception& e) { message(error, error_len, e.what()); }
      catch (...) { message(error, error_len, "HDiff generation failed"); }
    return 0;
}
extern "C" void slick_hdiff_free(unsigned char* data) { std::free(data); }
extern "C" int slick_hdiff_sizes(const unsigned char* diff, size_t length,
    size_t* old_size, size_t* new_size) {
    if (length < 12) return 0;
    hpatch_singleCompressedDiffInfo info;
    if (!getSingleCompressedDiffInfo_mem(&info, diff, diff + length)) return 0;
    if (info.oldDataSize > SIZE_MAX || info.newDataSize > SIZE_MAX) return 0;
    if (info.compressedSize && std::strcmp(info.compressType, "zstd")) return 0;
    *old_size = static_cast<size_t>(info.oldDataSize);
    *new_size = static_cast<size_t>(info.newDataSize);
    return 1;
}
struct BoundedPlugin { hpatch_TDecompress base; size_t window_budget; };
static hpatch_decompressHandle bounded_open(hpatch_TDecompress* plugin,
    hpatch_StreamPos_t data_size, const hpatch_TStreamInput* stream,
    hpatch_StreamPos_t begin, hpatch_StreamPos_t end) {
    hpatch_decompressHandle handle = _zstd_open(plugin, data_size, stream, begin, end);
    if (!handle) return 0;
    const size_t budget = reinterpret_cast<BoundedPlugin*>(plugin)->window_budget;
    int log = 10;
    while (log < 30 && (static_cast<size_t>(1) << (log + 1)) <= budget) ++log;
    _zstd_TDecompress* decoder = static_cast<_zstd_TDecompress*>(handle);
    if (ZSTD_isError(ZSTD_DCtx_setParameter(decoder->s, ZSTD_d_windowLogMax, log))) {
        _zstd_close(plugin, handle); return 0;
    }
    return handle;
}
struct Cache { std::vector<unsigned char> data; size_t max; BoundedPlugin plugin; };
static hpatch_BOOL info_callback(sspatch_listener_t* listener,
    const hpatch_singleCompressedDiffInfo* info, hpatch_TDecompress** plugin,
    unsigned char** cache, unsigned char** cache_end) {
    Cache* state = static_cast<Cache*>(listener->import);
    const size_t extra = 1024 * 1024;
    if (state->max < extra || info->stepMemSize > state->max - extra) return hpatch_FALSE;
    try { state->data.resize(static_cast<size_t>(info->stepMemSize) + extra); }
    catch (...) { return hpatch_FALSE; }
    *plugin = info->compressedSize ? &state->plugin.base : 0;
    *cache = state->data.data(); *cache_end = *cache + state->data.size();
    return hpatch_TRUE;
}
extern "C" int slick_hdiff_apply(const unsigned char* old, size_t old_len,
    const unsigned char* diff, size_t diff_len, unsigned char* out, size_t out_len,
    size_t max_cache) {
    try {
        static const unsigned char empty = 0;
        unsigned char empty_out = 0;
        if (!old_len) old = &empty;
        if (!out_len) out = &empty_out;
        // Decoder error state and allocation limits belong to this call, never
        // the global demo plugin (Python can apply concurrently without the GIL).
        Cache cache = {{}, max_cache, {zstdDecompressPlugin, max_cache}};
        cache.plugin.base.open = bounded_open;
        sspatch_listener_t listener = {&cache, info_callback, 0};
        return patch_single_stream_mem(&listener, out, out + out_len, old, old + old_len,
            diff, diff + diff_len, 0, 1) ? 1 : 0;
    } catch (...) { return 0; }
}
