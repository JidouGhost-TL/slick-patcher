// See string.h: stdio declares only; the decoder path never calls it.
#ifndef HP_FAKE_STDIO_H
#define HP_FAKE_STDIO_H
#include <stddef.h>
typedef struct hp_file hp_FILE;
extern hp_FILE* stderr;
int fprintf(hp_FILE* stream, const char* format, ...);
int printf(const char* format, ...);
#endif
