/*
 * agg/scalar.h - scalar comparators shared across agg/ (NaN-aware float8 in PostgreSQL's order, signed/unsigned integers, 128-bit sums, and qsort/bsearch comparators via core/cmp.h).
 */
#ifndef SIFT_AGG_SCALAR_H
#define SIFT_AGG_SCALAR_H

#include <stdbool.h>
#include <stdint.h>

#include "agg/vec.h"
#include "core/cmp.h"

static inline bool
sift_f8_eq(double a, double b)
{
	return sift_f8_cmp(a, b) == 0;
}

static inline int
sift_cmp_f8(const void *a, const void *b)
{
	return sift_f8_cmp(*(const double *) a, *(const double *) b);
}

static inline int
sift_i32_cmp(int32_t a, int32_t b)
{
	return SIFT_CMP3(a, b);
}

static inline int
sift_u32_cmp(uint32_t a, uint32_t b)
{
	return SIFT_CMP3(a, b);
}

static inline int
sift_i64_cmp(int64_t a, int64_t b)
{
	return SIFT_CMP3(a, b);
}

static inline int
sift_u64_cmp(uint64_t a, uint64_t b)
{
	return SIFT_CMP3(a, b);
}

static inline int
sift_i128_cmp(SiftI128 a, SiftI128 b)
{
	return a.hi != b.hi ? SIFT_CMP3(a.hi, b.hi) : SIFT_CMP3(a.lo, b.lo);
}

#endif							/* SIFT_AGG_SCALAR_H */
