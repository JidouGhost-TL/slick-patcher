// See string.h.
#ifndef HP_FAKE_ERRNO_H
#define HP_FAKE_ERRNO_H
extern int hp_errno;
#define errno hp_errno
#endif
