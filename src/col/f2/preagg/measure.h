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

static inline double
sift_preagg_extreme_f8(const SiftPreaggMeasure *a, bool min)
{
	if (min && (a->flags & SIFT_PM_HAS_NONNAN))
		return a->u.f.min_f;
	return a->flags & SIFT_PM_HAS_NAN ? NAN : a->u.f.max_f;
}

static inline void
sift_preagg_add_i64(SiftPreaggMeasure *a, int64 v)
{
	a->u.i.min_i = a->count_nonnull == 0 ? v : Min(a->u.i.min_i, v);
	a->u.i.max_i = a->count_nonnull == 0 ? v : Max(a->u.i.max_i, v);
	sift_preagg_sum_i64(a, v, 1);
}

static inline void
sift_preagg_add_finite(SiftPreaggMeasure *a, double v)
{
	const double prev = a->u.f.sum_hi;
	const double sum = prev + v;

	a->u.f.sum_lo += fabs(prev) >= fabs(v) ? (prev - sum) + v : (v - sum) + prev;
	a->u.f.sum_hi = sum;
	if (!isfinite(sum) || !isfinite(a->u.f.sum_lo))
		a->flags |= SIFT_PM_SUM_OVERFLOW;
}

static inline void
sift_preagg_extend_f8(SiftPreaggMeasure *a, double min, double max)
{
	if (!(a->flags & SIFT_PM_HAS_NONNAN) || min < a->u.f.min_f)
		a->u.f.min_f = min;
	if (!(a->flags & SIFT_PM_HAS_NONNAN) || max > a->u.f.max_f)
		a->u.f.max_f = max;
	a->flags |= SIFT_PM_HAS_NONNAN;
}

static inline void
sift_preagg_add_f8(SiftPreaggMeasure *a, double v, bool sum)
{
	a->count_nonnull++;
	a->flags |= SIFT_PM_IS_FLOAT;
	if (isnan(v))
	{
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
	sift_preagg_extend_f8(a, v, v);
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
		if (src->flags & SIFT_PM_SUM_OVERFLOW)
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
		if (src->flags & SIFT_PM_HAS_NONNAN)
			sift_preagg_extend_f8(dst, src->u.f.min_f, src->u.f.max_f);
	}
	else
	{
		const uint64 lo = (uint64) dst->u.i.sum_lo + (uint64) src->u.i.sum_lo;
		const int64 hi = (int64) ((uint64) dst->u.i.sum_hi + (uint64) src->u.i.sum_hi + (lo < (uint64) dst->u.i.sum_lo));

		if ((dst->u.i.sum_hi < 0) == (src->u.i.sum_hi < 0) && (hi < 0) != (dst->u.i.sum_hi < 0))
			return false;
		dst->u.i.sum_hi = hi;
		dst->u.i.sum_lo = (int64) lo;
		dst->u.i.min_i = Min(dst->u.i.min_i, src->u.i.min_i);
		dst->u.i.max_i = Max(dst->u.i.max_i, src->u.i.max_i);
	}
	dst->count_nonnull += src->count_nonnull;
	dst->flags |= src->flags;
	return true;
}

#endif
