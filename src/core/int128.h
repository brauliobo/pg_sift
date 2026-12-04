/*
 * core/int128.h - a signed 128-bit integer from its high and low 64-bit words. The words are joined unsigned: a left shift of a negative high word is undefined.
 */
#ifndef SIFT_CORE_INT128_H
#define SIFT_CORE_INT128_H

#include <stdint.h>

static inline __int128
sift_i128_from_parts(int64_t hi, uint64_t lo)
{
	return (__int128) (((unsigned __int128) (uint64_t) hi << 64) | lo);
}

#endif
