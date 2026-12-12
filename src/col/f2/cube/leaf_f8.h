/*
 * col/f2/cube/leaf_f8.h - the float sums of the scope cubes: an addition that tells when a sum keeps a NaN the heap may not give.
 */
#ifndef SIFT_COL_SCOPE_LEAF_F8_H
#define SIFT_COL_SCOPE_LEAF_F8_H

#include "core/host.h"
#include "core/cmp.h"

#include "col/f2/cube/meta.h"

/* false when a float sum meets NaNs of distinct bits, a signaling NaN or a NaN and an infinity */
static pg_noinline bool
sift_scube_f8_nan_kept(double prev, double x, double sum)
{
	return !sift_f8_signaling(prev) && !sift_f8_signaling(x) && !(isnan(prev) && isinf(x)) && !(isinf(prev) && isnan(x)) &&
		(!isnan(prev) || memcmp(&sum, &prev, sizeof(sum)) == 0) && (!isnan(x) || memcmp(&sum, &x, sizeof(sum)) == 0);
}

/* *sum += x; false when the sum keeps a NaN no fold can match with the heap: a cube folds member by member, the heap in row order,
 * so the measure is marked SIFT_SLA_SKIP and answered from rows */
static inline bool
sift_scube_f8_add(double *sum, double x)
{
	const double prev = *sum;

	*sum = prev + x;
	return likely(!isnan(*sum)) || sift_scube_f8_nan_kept(prev, x, *sum);
}

/* l->sum_f += x, marking the leaf SIFT_SLA_SKIP as sift_scube_f8_add says */
static inline void
sift_scube_leaf_add_f(SiftScopeLeafAgg *l, double x)
{
	if (!sift_scube_f8_add(&l->sum_f, x))
		l->zflags |= SIFT_SLA_SKIP;
}

#endif
