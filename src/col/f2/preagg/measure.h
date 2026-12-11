#ifndef SIFT_PREAGG_MEASURE_H
#define SIFT_PREAGG_MEASURE_H

#include "col/f2/preagg/v2.h"

typedef enum SiftPreaggMeasureFn
{
	SPM_COUNT_STAR = 0,
	SPM_COUNT,
	SPM_SUM,
	SPM_AVG,
	SPM_MIN,
	SPM_MAX,
	SPM_COUNT_DISTINCT
} SiftPreaggMeasureFn;

static inline void
sift_preagg_sum_words(SiftPreaggMeasure *a, uint64 lo, int64 hi)
{
	const uint64 prev = (uint64) a->u.i.sum_lo;

	a->u.i.sum_lo = (int64) (prev + lo);
	a->u.i.sum_hi = (int64) ((uint64) a->u.i.sum_hi + (uint64) hi + (prev + lo < prev));
}

static inline void
sift_preagg_sum_i64(SiftPreaggMeasure *a, int64 v, int sign)
{
	const uint64 lo = sign > 0 ? (uint64) v : -(uint64) v;

	sift_preagg_sum_words(a, lo, -(sign > 0 ? v < 0 : v > 0));
	a->count_nonnull += sign;
}

static inline int64
sift_preagg_extreme_i64(const SiftPreaggMeasure *a, bool min)
{
	return min ? a->u.i.min_i : a->u.i.max_i;
}

/* A zero count means unknown: cells built without SiftPreaggPlan.extrema_counts keep none. Saturation keeps a lower bound. */
#define SIFT_PM_COUNT_SHIFT_MIN 8
#define SIFT_PM_COUNT_SHIFT_MAX 20
#define SIFT_PM_COUNT_MASK UINT32_C(0xfff)
#define SIFT_PM_EXTREMA_MASK (UINT32_MAX << SIFT_PM_COUNT_SHIFT_MIN)

static inline uint32
sift_preagg_extreme_count(const SiftPreaggMeasure *a, unsigned shift)
{
	return (a->flags >> shift) & SIFT_PM_COUNT_MASK;
}

static inline void
sift_preagg_set_extreme_count(SiftPreaggMeasure *a, unsigned shift, uint32 count)
{
	a->flags = (a->flags & ~(SIFT_PM_COUNT_MASK << shift)) | (Min(count, SIFT_PM_COUNT_MASK) << shift);
}

static inline void
sift_preagg_merge_extreme_count(SiftPreaggMeasure *a, unsigned shift, uint32 count, bool better, bool equal)
{
	if (better)
		sift_preagg_set_extreme_count(a, shift, count);
	else if (equal)
		sift_preagg_set_extreme_count(a, shift, sift_preagg_extreme_count(a, shift) + count);
}

static inline void
sift_preagg_add_i64(SiftPreaggMeasure *a, int64 v)
{
	const bool first = a->count_nonnull == 0;

	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, 1, first || v < a->u.i.min_i, v == a->u.i.min_i);
	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, 1, first || v > a->u.i.max_i, v == a->u.i.max_i);
	a->u.i.min_i = first ? v : Min(a->u.i.min_i, v);
	a->u.i.max_i = first ? v : Max(a->u.i.max_i, v);
	sift_preagg_sum_i64(a, v, 1);
}

static inline void
sift_preagg_add_finite(SiftPreaggMeasure *a, double v)
{
	const double prev = a->u.f.sum_hi;
	const double sum = prev + v;

	if (a->flags & SIFT_PM_HAS_NAN)
		return;
	a->u.f.sum_lo += fabs(prev) >= fabs(v) ? (prev - sum) + v : (v - sum) + prev;
	a->u.f.sum_hi = sum;
	if (!isfinite(sum) || !isfinite(a->u.f.sum_lo))
		a->flags |= SIFT_PM_SUM_OVERFLOW;
}

/* -0.0 and +0.0 compare equal but are different results: the later rows' one is the extreme (sift_f8_takes), which counts only the rows with its bits */
static inline bool
sift_preagg_f8_same(double a, double b)
{
	return memcmp(&a, &b, sizeof(a)) == 0;
}

static inline void
sift_preagg_extend_f8(SiftPreaggMeasure *a, double min, double max, uint32 nmin, uint32 nmax)
{
	const bool first = !(a->flags & SIFT_PM_HAS_NONNAN),
				same_min = sift_preagg_f8_same(min, a->u.f.min_f),
				same_max = sift_preagg_f8_same(max, a->u.f.max_f),
				new_min = first || (!same_min && sift_f8_takes(min, a->u.f.min_f, true)),
				new_max = first || (!same_max && sift_f8_takes(max, a->u.f.max_f, false));

	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, nmin, new_min, same_min);
	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, nmax, new_max, same_max);
	if (new_min)
		a->u.f.min_f = min;
	if (new_max)
		a->u.f.max_f = max;
	a->flags |= SIFT_PM_HAS_NONNAN;
}

static inline void
sift_preagg_add_f8(SiftPreaggMeasure *a, double v, bool sum)
{
	const bool	neg_zero = v == 0 && signbit(v) && (a->count_nonnull == 0 || (a->flags & SIFT_PM_SUM_NEG_ZERO));

	a->flags = neg_zero ? a->flags | SIFT_PM_SUM_NEG_ZERO : a->flags & ~SIFT_PM_SUM_NEG_ZERO;
	a->count_nonnull++;
	a->flags |= SIFT_PM_IS_FLOAT;
	if (isnan(v))
	{
		a->u.f.sum_hi = v;
		a->u.f.sum_lo = 0;
		a->flags |= SIFT_PM_HAS_NAN;
		a->non_finite++;
		return;
	}
	if (isinf(v))
	{
		a->flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
		a->non_finite++;
	}
	else if (sum)
		sift_preagg_add_finite(a, v);
	sift_preagg_extend_f8(a, v, v, 1, 1);
}

/* Whether the sum t + lo of the rows left is a zero whose sign the cell no longer knows: -0.0 when they are all -0.0, +0.0 when they are not */
static inline bool
sift_preagg_sum_sign_lost(const SiftPreaggMeasure *pm, double t, double lo)
{
	return t == 0 && lo == 0 && pm->count_nonnull > 1 && !(pm->flags & SIFT_PM_SUM_NEG_ZERO);
}

/* The sum of the later rows src folded into dst: the last NaN is the sum, a sum past the range of a double its running mean */
static inline void
sift_preagg_merge_sum_f8(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src)
{
	if (src->flags & SIFT_PM_HAS_NAN)
	{
		dst->u.f.sum_hi = src->u.f.sum_hi;
		dst->u.f.sum_lo = 0;
	}
	else if (dst->flags & SIFT_PM_HAS_NAN)
		return;
	else if (src->flags & SIFT_PM_SUM_OVERFLOW)
	{
		if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
		{
			dst->u.f.sum_hi = src->u.f.sum_hi;
			dst->u.f.sum_lo = src->u.f.sum_lo;
		}
		else if (signbit(dst->u.f.sum_hi) != signbit(src->u.f.sum_hi))
			dst->u.f.sum_lo = NAN;
	}
	else if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
	{
		sift_preagg_add_finite(dst, src->u.f.sum_hi);
		sift_preagg_add_finite(dst, src->u.f.sum_lo);
	}
}

static inline bool
sift_preagg_measure_merge(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src)
{
	if (dst->count_nonnull == 0)
	{
		*dst = *src;
		return true;
	}
	if (src->count_nonnull == 0)
		return true;
	if ((dst->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) != (src->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) ||
		((dst->flags & SIFT_PM_IS_NUM64) && dst->scale != src->scale) ||
		PG_UINT64_MAX - dst->count_nonnull < src->count_nonnull)
		return false;
	if (dst->flags & SIFT_PM_IS_FLOAT)
	{
		if (PG_UINT32_MAX - dst->non_finite < src->non_finite)
			return false;
		dst->non_finite += src->non_finite;
		sift_preagg_merge_sum_f8(dst, src);
		if (src->flags & SIFT_PM_HAS_NONNAN)
			sift_preagg_extend_f8(dst, src->u.f.min_f, src->u.f.max_f,
								 sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN), sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX));
	}
	else
	{
		const uint64 lo = (uint64) dst->u.i.sum_lo + (uint64) src->u.i.sum_lo;
		const int64 hi = (int64) ((uint64) dst->u.i.sum_hi + (uint64) src->u.i.sum_hi + (lo < (uint64) dst->u.i.sum_lo));

		if ((dst->u.i.sum_hi < 0) == (src->u.i.sum_hi < 0) && (hi < 0) != (dst->u.i.sum_hi < 0))
			return false;
		dst->u.i.sum_hi = hi;
		dst->u.i.sum_lo = (int64) lo;
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MIN, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN),
									   src->u.i.min_i < dst->u.i.min_i, src->u.i.min_i == dst->u.i.min_i);
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MAX, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX),
									   src->u.i.max_i > dst->u.i.max_i, src->u.i.max_i == dst->u.i.max_i);
		dst->u.i.min_i = Min(dst->u.i.min_i, src->u.i.min_i);
		dst->u.i.max_i = Max(dst->u.i.max_i, src->u.i.max_i);
	}
	dst->count_nonnull += src->count_nonnull;
	dst->flags = ((dst->flags | (src->flags & ~SIFT_PM_EXTREMA_MASK)) & ~SIFT_PM_SUM_NEG_ZERO) | (dst->flags & src->flags & SIFT_PM_SUM_NEG_ZERO);
	return true;
}

#endif
