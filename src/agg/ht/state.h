/*
 * agg/ht/state.h - the aggregate states a group keeps in the state block of its table (agg/ht/ht.h) when they do not fit
 * the 32 bytes of the slot: the exact sum of a wide integer or numeric with its count (sum, avg), the minimum and maximum of a
 * 128-bit value, and the running variance of a float8 (stddev, variance). Every state is a multiple of 16 bytes, starts zeroed (an
 * empty state: n == 0) and is merged by the same functions that build it, in any order; the variance is exact in the order of
 * the merge only up to float rounding, like every float8 sum (sift.agg_exact_float).
 */
#ifndef SIFT_AGG_GROUP_STATE_H
#define SIFT_AGG_GROUP_STATE_H

#include "agg/vec.h"

static inline void
sift_i128_add(SiftI128 *a, SiftI128 b)
{
	const uint64 lo = a->lo + b.lo;

	a->hi = (int64) ((uint64) a->hi + (uint64) b.hi + (lo < a->lo));
	a->lo = lo;
}

static inline SiftI128
sift_i128_of_i64(int64 v)
{
	SiftI128	r = {(uint64) v, v < 0 ? -1 : 0};

	return r;
}

typedef struct SiftStateSum128
{
	SiftI128	sum;
	int64		n;
	int64		pad;
} SiftStateSum128;

#endif							/* SIFT_AGG_GROUP_STATE_H */
