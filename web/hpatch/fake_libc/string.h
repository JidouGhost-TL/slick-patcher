// Minimal freestanding headers: exactly what patch.c, the zstd
// decompress plugin, and zstddeclib.c declare. No libc behind them;
// definitions live in shim.c (mem*/strcmp/malloc) or nowhere
// (assert/stdio are compile-time only on this path).
#ifndef HP_FAKE_STRING_H
#define HP_FAKE_STRING_H
#include <stddef.h>
void* memcpy(void* dest, const void* src, size_t n);
void* memmove(void* dest, const void* src, size_t n);
void* memset(void* dest, int value, size_t n);
int memcmp(const void* left, const void* right, size_t n);
int strcmp(const char* left, const char* right);
size_t strlen(const char* s);
char* strerror(int errnum);
#endif
