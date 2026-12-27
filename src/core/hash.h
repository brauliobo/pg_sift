#ifndef SIFT_HASH_H
#define SIFT_HASH_H
#include <stdint.h>
#define SIFT_FIB64	UINT64_C(0x9E3779B97F4A7C15)	/* 2^64 / golden ratio: the good bits are the top ones */
#define SIFT_FOLD64	UINT64_C(0xD6E8FEB86659FD93)	/* the multiplier that follows a xor in a fold */
#define SIFT_FMIX64_A	UINT64_C(0xFF51AFD7ED558CCD)	/* the two multipliers of the 64 bit finalizer of MurmurHash3 */
#define SIFT_FMIX64_B	UINT64_C(0xC4CEB9FE1A85EC53)
static inline uint64_t
sift_fib64(uint64_t x)
{
	return x * SIFT_FIB64;
}
static inline uint64_t
sift_fold64(uint64_t h, uint64_t v)
{
	return (h ^ v) * SIFT_FOLD64;
}
static inline uint64_t
sift_fmix64(uint64_t x)
{
	x ^= x >> 33;
	x *= SIFT_FMIX64_A;
	x ^= x >> 33;
	x *= SIFT_FMIX64_B;
	return x ^ (x >> 33);
}
#endif
