#ifndef SIFT_PREAGG_MEASURE_H
#define SIFT_PREAGG_MEASURE_H

#include "col/f2/preagg/v2.h"

static inline void
sift_preagg_add_i64(SiftPreaggMeasure *a, int64 v)
{
	uint64		lo = (uint64) a->u.i.sum_lo;

	a->u.i.min_i = a->count_nonnull == 0 ? v : Min(a->u.i.min_i, v);
	a->u.i.max_i = a->count_nonnull == 0 ? v : Max(a->u.i.max_i, v);
	a->count_nonnull++;
	sift_pag_sum_add(&lo, &a->u.i.sum_hi, v);
	a->u.i.sum_lo = (int64) lo;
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
sift_preagg_add_f8(SiftPreaggMeasure *a, double v)
{
	a->count_nonnull++;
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
	else
		sift_preagg_add_finite(a, v);
	if (!(a->flags & SIFT_PM_HAS_NONNAN) || v < a->u.f.min_f)
		a->u.f.min_f = v;
	if (!(a->flags & SIFT_PM_HAS_NONNAN) || v > a->u.f.max_f)
		a->u.f.max_f = v;
	a->flags |= SIFT_PM_HAS_NONNAN;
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
			dst->u.f.sum_hi = src->u.f.sum_hi;
			dst->u.f.sum_lo = src->u.f.sum_lo;
		}
		else if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
		{
			sift_preagg_add_finite(dst, src->u.f.sum_hi);
			sift_preagg_add_finite(dst, src->u.f.sum_lo);
		}
		if (src->flags & SIFT_PM_HAS_NONNAN)
		{
			dst->u.f.min_f = dst->flags & SIFT_PM_HAS_NONNAN ? Min(dst->u.f.min_f, src->u.f.min_f) : src->u.f.min_f;
			dst->u.f.max_f = dst->flags & SIFT_PM_HAS_NONNAN ? Max(dst->u.f.max_f, src->u.f.max_f) : src->u.f.max_f;
		}
	}
	else
	{
		const uint64 lo = (uint64) dst->u.i.sum_lo + (uint64) src->u.i.sum_lo;

		dst->u.i.sum_hi += src->u.i.sum_hi + (lo < (uint64) dst->u.i.sum_lo);
		dst->u.i.sum_lo = (int64) lo;
		dst->u.i.min_i = Min(dst->u.i.min_i, src->u.i.min_i);
		dst->u.i.max_i = Max(dst->u.i.max_i, src->u.i.max_i);
	}
	dst->count_nonnull += src->count_nonnull;
	dst->flags |= src->flags;
	return true;
}

#endif
