// See string.h: malloc/free are the growable bump pool in shim.c.
#ifndef HP_FAKE_STDLIB_H
#define HP_FAKE_STDLIB_H
#include <stddef.h>
void* malloc(size_t size);
void* calloc(size_t count, size_t size);
void free(void* ptr);
typedef int (*hp_compare_fn)(const void* left, const void* right);
void qsort(void* base, size_t count, size_t width, hp_compare_fn compare);
#endif
