// See string.h: asserts compile out; every failure surfaces as a
// zero/NULL return the JS wrapper checks.
#ifndef HP_FAKE_ASSERT_H
#define HP_FAKE_ASSERT_H
#define assert(expression) ((void)0)
#endif
