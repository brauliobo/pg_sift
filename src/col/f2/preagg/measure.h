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

/* min and max of later values not NaN into a: a max under SIFT_PM_HAS_NAN, where max_f holds the NaN of the mean, is NaN */
static inline void
sift_preagg_extend_f8(SiftPreaggMeasure *a, double min, double max, uint32 nmin, uint32 nmax)
{
	const bool first = !(a->flags & SIFT_PM_HAS_NONNAN),
				nan = (a->flags & SIFT_PM_HAS_NAN) != 0,
				same_min = sift_preagg_f8_same(min, a->u.f.min_f),
				same_max = sift_preagg_f8_same(max, a->u.f.max_f),
				new_min = first || (!same_min && sift_f8_takes(min, a->u.f.min_f, true)),
				new_max = first || (!same_max && sift_f8_takes(max, a->u.f.max_f, false));

	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, nmin, new_min, same_min);
	if (!nan)
		sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, nmax, new_max, same_max);
	if (new_min)
		a->u.f.min_f = min;
	if (new_max && !nan)
		a->u.f.max_f = max;
	a->flags |= SIFT_PM_HAS_NONNAN;
}

/* v of a float4 or float8 measure into a: a NaN after another by the server's addition of sum (sum_lo) and of avg (max_f), and as the last NaN (sum_hi) */
static inline void
sift_preagg_add_f8(SiftPreaggMeasure *a, double v, bool sum, bool float4)
{
	const bool	neg_zero = v == 0 && signbit(v) && (a->count_nonnull == 0 || (a->flags & SIFT_PM_SUM_NEG_ZERO));

	if (isnan(v) && (a->flags & SIFT_PM_HAS_NAN))
	{
		a->u.f.sum_lo = sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(a), v);
		a->u.f.max_f = sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(a), v);
	}
	else if (isnan(v))
		a->u.f.sum_lo = a->u.f.max_f = v;
	a->flags = neg_zero ? a->flags | SIFT_PM_SUM_NEG_ZERO : a->flags & ~SIFT_PM_SUM_NEG_ZERO;
	a->count_nonnull++;
	a->flags |= SIFT_PM_IS_FLOAT;
	if (!isfinite(v) || (v == 0 && signbit(v)))
		a->special++;
	if (isnan(v))
	{
		a->u.f.sum_hi = v;
		a->flags |= SIFT_PM_HAS_NAN;
		return;
	}
	if (isinf(v))
		a->flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
	else if (sum)
		sift_preagg_add_finite(a, v);
	sift_preagg_extend_f8(a, v, v, 1, 1);
}

/* Remove one finite non-NaN float4/float8 value v from a; returns false if extrema, overflow, or special state prevents exact retraction. */
static inline bool
sift_preagg_sub_f8(SiftPreaggMeasure *a, double v, bool sum, bool float4)
{
	const bool	eq_min = sift_preagg_f8_same(v, a->u.f.min_f);
	const bool	eq_max = sift_preagg_f8_same(v, a->u.f.max_f);
	const uint32 min_c = sift_preagg_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN);
	const uint32 max_c = sift_preagg_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX);

	(void) float4;
	if (a->count_nonnull == 0 || (a->flags & SIFT_PM_HAS_NAN) || !isfinite(v))
		return false;
	if (a->count_nonnull == 1)
	{
		if (!eq_min || !eq_max)
			return false;
		memset(a, 0, sizeof(*a));
		return true;
	}
	if (sum && (a->flags & SIFT_PM_SUM_OVERFLOW))
		return false;
	if (eq_min && (min_c <= 1 || min_c >= SIFT_PM_COUNT_MASK))
		return false;
	if (eq_max && (max_c <= 1 || max_c >= SIFT_PM_COUNT_MASK))
		return false;
	if (v == 0 && signbit(v) && a->special == 0)
		return false;
	if (eq_min)
		sift_preagg_set_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, min_c - 1);
	if (eq_max)
		sift_preagg_set_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, max_c - 1);
	if (sum)
	{
		sift_preagg_add_finite(a, -v);
		if (a->flags & SIFT_PM_SUM_OVERFLOW)
			return false;
	}
	a->count_nonnull--;
	if (v == 0 && signbit(v))
		a->special--;
	return true;
}

/* The sum of the later rows src folded into dst: a NaN is the sum and the mean (sift_nan_fold of the two) and src's last NaN the last, a sum past the range of a double its running mean */
static inline void
sift_preagg_merge_sum_f8(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
{
	if (src->flags & SIFT_PM_HAS_NAN)
	{
		const bool	nan = (dst->flags & SIFT_PM_HAS_NAN) != 0;

		dst->u.f.sum_lo = nan ? sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(dst), sift_pm_nan_sum(src)) : sift_pm_nan_sum(src);
		dst->u.f.max_f = nan ? sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(dst), sift_pm_nan_avg(src)) : sift_pm_nan_avg(src);
		dst->u.f.sum_hi = sift_pm_nan(src);
		dst->flags |= SIFT_PM_HAS_NAN;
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
sift_preagg_measure_merge(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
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
		if (PG_UINT32_MAX - dst->special < src->special)
			return false;
		dst->special += src->special;
		sift_preagg_merge_sum_f8(dst, src, float4);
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
