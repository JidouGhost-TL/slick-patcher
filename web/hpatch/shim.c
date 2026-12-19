// Freestanding libc shims for the wasm applier: mem* + strcmp and a
// growable bump allocator behind malloc/free. Single-shot by design:
// free is a no-op, hp_reset() discards everything for the next apply.
// malloc(0) returns NULL (legal C; every caller treats NULL as failure),
// so zero-length buffers must round up before allocating.
// Serial use only — the JS wrapper never overlaps applies.
#include <stddef.h>
#include <stdint.h>

void* memcpy(void* dest, const void* src, size_t n) {
    uint8_t* d = (uint8_t*)dest;
    const uint8_t* s = (const uint8_t*)src;
    for (size_t i = 0; i < n; i++) {
        d[i] = s[i];
    }
    return dest;
}

void* memmove(void* dest, const void* src, size_t n) {
    uint8_t* d = (uint8_t*)dest;
    const uint8_t* s = (const uint8_t*)src;
    if (d < s) {
        for (size_t i = 0; i < n; i++) {
            d[i] = s[i];
        }
    } else if (d > s) {
        for (size_t i = n; i > 0; i--) {
            d[i - 1] = s[i - 1];
        }
    }
    return dest;
}

void* memset(void* dest, int value, size_t n) {
    uint8_t* d = (uint8_t*)dest;
    for (size_t i = 0; i < n; i++) {
        d[i] = (uint8_t)value;
    }
    return dest;
}

int memcmp(const void* left, const void* right, size_t n) {
    const uint8_t* l = (const uint8_t*)left;
    const uint8_t* r = (const uint8_t*)right;
    for (size_t i = 0; i < n; i++) {
        if (l[i] != r[i]) {
            return (int)l[i] - (int)r[i];
        }
    }
    return 0;
}

int strcmp(const char* left, const char* right) {
    while (*left && *left == *right) {
        left++;
        right++;
    }
    return (unsigned char)*left - (unsigned char)*right;
}

size_t strlen(const char* s) {
    const char* p = s;
    while (*p) {
        p++;
    }
    return (size_t)(p - s);
}

char* strerror(int errnum) {
    (void)errnum;
    return "";
}

typedef struct hp_file hp_FILE;
hp_FILE* stderr = 0;
int hp_errno = 0;

int fprintf(hp_FILE* stream, const char* format, ...) {
    (void)stream;
    (void)format;
    return -1;
}

int printf(const char* format, ...) {
    (void)format;
    return -1;
}

extern uint8_t __heap_base;

static uintptr_t bump = 0;

void hp_reset(void) {
    // Discards everything: stale bytes stay in memory but every live
    // pointer dies here. Serial use only; one apply at a time.
    bump = 0;
}

void* hp_malloc(size_t size) {
    if (size == 0) {
        return 0;
    }
    if (bump == 0) {
        bump = ((uintptr_t)&__heap_base + 15) & ~(uintptr_t)15;
    }
    // Reject before rounding: size+15 wraps near 4GiB (this also keeps
    // the (size_t)-1 error sentinel unallocatable).
    if (size + 15 < size) {
        return 0;
    }
    size = (size + 15) & ~(size_t)15;
    uintptr_t end = bump + size;
    if (end < bump) {
        return 0;
    }
    // Grow linear memory (64 KiB pages) past the new top.
    size_t have = __builtin_wasm_memory_size(0) * 65536u;
    if (end > have) {
        size_t need = (end - have + 65535) / 65536;
        if (__builtin_wasm_memory_grow(0, need) == (size_t)-1) {
            return 0;
        }
    }
    void* out = (void*)bump;
    bump = end;
    return out;
}

void* malloc(size_t size) {
    return hp_malloc(size);
}

void* calloc(size_t count, size_t size) {
    if (count != 0 && size > (size_t)-1 / count) {
        return 0;
    }
    size_t total = count * size;
    void* out = hp_malloc(total);
    if (out) {
        memset(out, 0, total);
    }
    return out;
}

void free(void* ptr) {
    (void)ptr;
}

typedef int (*hp_compare_fn)(const void* left, const void* right);

static void hp_swap(uint8_t* a, uint8_t* b, size_t width) {
    for (size_t i = 0; i < width; i++) {
        uint8_t t = a[i];
        a[i] = b[i];
        b[i] = t;
    }
}

// Iterative quicksort with an insertion-sort finish. Required at link
// (patch.c sorts cover tables) but believed unreached on this build's
// mem-stream path; kept working regardless, so a wrong belief degrades
// to slowness, never corruption. Worst-case stack is logarithmic
// (smaller side first); the swap buffer is one element on the C stack.
// The whole-array insertion finish repairs order even if the depth
// guard below ever dropped a range, at O(n^2) worst case.
void qsort(void* base, size_t count, size_t width, hp_compare_fn compare) {
    uint8_t* data = (uint8_t*)base;
    if (count < 2 || width == 0) {
        return;
    }
    // Explicit stack of (lo, hi) ranges; depth stays under 64 by always
    // pushing the larger side.
    size_t stack[64][2];
    size_t depth = 0;
    stack[0][0] = 0;
    stack[0][1] = count;
    depth = 1;
    while (depth > 0) {
        depth--;
        size_t lo = stack[depth][0];
        size_t hi = stack[depth][1];
        while (hi - lo > 16) {
            size_t mid = lo + (hi - lo) / 2;
            hp_swap(data + mid * width, data + (hi - 1) * width, width);
            size_t store = lo;
            for (size_t i = lo; i + 1 < hi; i++) {
                if (compare(data + i * width, data + (hi - 1) * width) < 0) {
                    hp_swap(data + i * width, data + store * width, width);
                    store++;
                }
            }
            hp_swap(data + store * width, data + (hi - 1) * width, width);
            if (store - lo < hi - (store + 1)) {
                if (store + 1 < hi && depth < 64) {
                    stack[depth][0] = store + 1;
                    stack[depth][1] = hi;
                    depth++;
                }
                hi = store;
            } else {
                if (lo < store && depth < 64) {
                    stack[depth][0] = lo;
                    stack[depth][1] = store;
                    depth++;
                }
                lo = store + 1;
            }
        }
    }
    for (size_t i = 1; i < count; i++) {
        size_t j = i;
        while (j > 0 &&
               compare(data + j * width, data + (j - 1) * width) < 0) {
            hp_swap(data + j * width, data + (j - 1) * width, width);
            j--;
        }
    }
}
