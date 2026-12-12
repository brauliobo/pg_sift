/*
 * agg/fsum.h - the float8 sum of Sift Aggregate that gives the same bits for any order of the rows and any split of them between processes.
 *
 * A float is split along a fixed grid of 26-bit bins whose edges are bit positions of the number line (bit P of the grid is 2^(P - 1074)). The state keeps the three top bins, from the bin of the largest
 * number met (its anchor) down, each as the plain integer sum of the bin's digits of every number: the digits of a number do not depend on the other numbers, an integer sum is exact in any order, and a
 * larger anchor drops the whole lowest bins (what a number has below the three bins is not kept, in any order). The three bins hold the 53 bits of a number whose top bit is in the anchor bin, so the sum of
 * one number is that number. The columns have 37 bits of room above a digit: a group may hold 2^37 numbers.
 *
 * The state is a AggAcc whose columns are v0, v1 and aux (the anchor bin, then the two below). n holds the count of rows in its low 48 bits, the anchor bin + 1 above them (0: no number but zeros yet) and
 * the flags of the numbers that are not finite. A NaN, or an infinity of each sign, is a flag: the sum is the NaN the aggregate's addition leaves of the NaNs met (sift_nan_fold by the
 * SiftNanOp of sum or avg; its bits in v0, the bins dropped), quiet unless it is the only number, else the NaN
 * of sift_f8_inf_nan when both infinities were met, else that infinity. A +0.0 is a flag too: the sum of
 * numbers that are all zeros is -0.0 without it, as PostgreSQL's float8pl from the first row gives.
 */
#ifndef SIFT_AGG_FSUM_H
#define SIFT_AGG_FSUM_H

#include <math.h>

#include "utils/float.h"

#include "agg/acc_type.h"
#include "core/nan_fold.h"

#define SIFT_AGG_FSUM_BITS			26
#define SIFT_AGG_FSUM_MASK			((UINT64CONST(1) << SIFT_AGG_FSUM_BITS) - 1)
#define SIFT_AGG_FSUM_COUNT_BITS	48
#define SIFT_AGG_FSUM_COUNT_MASK	((UINT64CONST(1) << SIFT_AGG_FSUM_COUNT_BITS) - 1)
#define SIFT_AGG_FSUM_TOP_SHIFT	48
#define SIFT_AGG_FSUM_FLAG_SHIFT	56
#define SIFT_AGG_FSUM_NAN			1
#define SIFT_AGG_FSUM_PINF			2
#define SIFT_AGG_FSUM_NINF			4
#define SIFT_AGG_FSUM_POS_ZERO		8
#define SIFT_AGG_FSUM_FLAG_MASK		(UINT64CONST(15) << SIFT_AGG_FSUM_FLAG_SHIFT)
#define SIFT_AGG_FSUM_MAX_ROWS		137438953472	/* 2^37 */
#define SIFT_AGG_FSUM_F8_SAFE_TOP	79			/* SIFT_AGG_FSUM_MAX_ROWS numbers below this anchor bin (2^980) sum below DBL_MAX */
#define SIFT_AGG_FSUM_F4_SAFE_TOP	44			/* ... and below this one (2^70) below FLT_MAX */

static inline int64
fsum_count(const AggAcc *a)
{
	return (int64) ((uint64) a->n & SIFT_AGG_FSUM_COUNT_MASK);
}

/* the anchor bin, -1 when no number but zeros was folded */
static inline int
fsum_top(const AggAcc *a)
{
	return (int) (((uint64) a->n >> SIFT_AGG_FSUM_TOP_SHIFT) & 0xff) - 1;
}

static inline unsigned
fsum_flags(const AggAcc *a)
{
	return (unsigned) ((uint64) a->n >> SIFT_AGG_FSUM_FLAG_SHIFT);
}

static inline void
fsum_set_top(AggAcc *a, int top)
{
	a->n = (int64) (((uint64) a->n & ~((UINT64CONST(0xff)) << SIFT_AGG_FSUM_TOP_SHIFT)) | ((uint64) (top + 1) << SIFT_AGG_FSUM_TOP_SHIFT));
}

static inline void
fsum_cols(const AggAcc *a, int64 c[3])
{
	c[0] = (int64) a->v0;
	c[1] = a->v1;
	c[2] = a->aux;
}

static inline void
fsum_set_cols(AggAcc *a, const int64 c[3])
{
	a->v0 = (uint64) c[0];
	a->v1 = c[1];
	a->aux = c[2];
}

/* the columns of a state anchored delta bins lower, as they are under the higher anchor */
static inline void
fsum_shift(int64 c[3], int delta)
{
	for (int k = 2; k >= 0; k--)
		c[k] = k >= delta ? c[k - delta] : 0;
}

static inline void
fsum_raise(AggAcc *a, int top)
{
	const int	cur = fsum_top(a);

	if (cur >= 0)
	{
		int64		c[3];

		fsum_cols(a, c);
		fsum_shift(c, top - cur);
		fsum_set_cols(a, c);
	}
	fsum_set_top(a, top);
}

/* one finite number that is not zero: its sign, mantissa and the grid position of the mantissa's lowest bit */
static inline void
fsum_deposit(AggAcc *a, double x)
{
	uint64		u;
	uint64		m;
	int			e;
	int			pos;
	int			top;
	int64		c[3];
	int			s;
	unsigned __int128 t;

	memcpy(&u, &x, sizeof(u));
	e = (int) ((u >> 52) & 0x7ff);
	m = (u & ((UINT64CONST(1) << 52) - 1)) | (e != 0 ? UINT64CONST(1) << 52 : 0);
	pos = e != 0 ? e - 1 : 0;
	top = (pos + 52) / SIFT_AGG_FSUM_BITS;
	if (top > fsum_top(a))
		fsum_raise(a, top);
	s = pos - SIFT_AGG_FSUM_BITS * (fsum_top(a) - 2);
	t = s >= 0 ? (unsigned __int128) m << s : (-s < 64 ? (unsigned __int128) (m >> -s) : 0);
	fsum_cols(a, c);
	if ((u >> 63) != 0)
	{
		c[0] -= (int64) (t >> (2 * SIFT_AGG_FSUM_BITS));
		c[1] -= (int64) ((t >> SIFT_AGG_FSUM_BITS) & SIFT_AGG_FSUM_MASK);
		c[2] -= (int64) (t & SIFT_AGG_FSUM_MASK);
	}
	else
	{
		c[0] += (int64) (t >> (2 * SIFT_AGG_FSUM_BITS));
		c[1] += (int64) ((t >> SIFT_AGG_FSUM_BITS) & SIFT_AGG_FSUM_MASK);
		c[2] += (int64) (t & SIFT_AGG_FSUM_MASK);
	}
	fsum_set_cols(a, c);
}

static inline bool
fsum_has_nan(const AggAcc *a)
{
	return (fsum_flags(a) & SIFT_AGG_FSUM_NAN) != 0;
}

static inline void
fsum_set_nan(AggAcc *a, double nan)
{
	memcpy(&a->v0, &nan, sizeof(a->v0));
	a->v1 = a->aux = 0;
	fsum_set_top(a, -1);
	a->n |= (int64) SIFT_AGG_FSUM_NAN << SIFT_AGG_FSUM_FLAG_SHIFT;
}

static inline double
fsum_nan(const AggAcc *a)
{
	double		nan;

	memcpy(&nan, &a->v0, sizeof(nan));
	return nan;
}

/* the sum of a state that holds a NaN: a lone NaN as it is, else quiet as float8pl leaves it */
static inline double
fsum_nan_sum(const AggAcc *a)
{
	return fsum_count(a) == 1 ? fsum_nan(a) : sift_f8_quiet(fsum_nan(a));
}

/* a float of any kind into the bins and flags of a state without a NaN */
static inline void
fsum_put(AggAcc *a, double x)
{
	if (isnan(x))
		fsum_set_nan(a, x);
	else if (isinf(x))
		a->n |= (int64) (x > 0 ? SIFT_AGG_FSUM_PINF : SIFT_AGG_FSUM_NINF) << SIFT_AGG_FSUM_FLAG_SHIFT;
	else if (x != 0)
		fsum_deposit(a, x);
	else if (!signbit(x))
		a->n |= (int64) SIFT_AGG_FSUM_POS_ZERO << SIFT_AGG_FSUM_FLAG_SHIFT;
}

/* a float of any kind into the bins and flags, a NaN after another by op; the caller counts the row */
static inline void
fsum_add(AggAcc *a, double x, SiftNanOp op)
{
	if (!fsum_has_nan(a))
		fsum_put(a, x);
	else if (isnan(x))
		fsum_set_nan(a, sift_nan_fold(op, fsum_nan_sum(a), x));
}

/* a state of the same group folded into d, its NaN after d's by op: the sum of the columns under the higher anchor */
static inline void
fsum_combine(AggAcc *d, const AggAcc *s, SiftNanOp op)
{
	const int	stop = fsum_top(s);
	const int64 n = fsum_count(d) + fsum_count(s);
	const uint64 flags = (uint64) (fsum_flags(d) | fsum_flags(s)) << SIFT_AGG_FSUM_FLAG_SHIFT;

	if (fsum_has_nan(s))
		fsum_set_nan(d, fsum_has_nan(d) ? sift_nan_fold(op, fsum_nan_sum(d), fsum_nan_sum(s)) : fsum_nan(s));
	else if (!fsum_has_nan(d) && stop >= 0)
	{
		int64		sc[3];
		int64		dc[3];

		if (stop > fsum_top(d))
			fsum_raise(d, stop);
		fsum_cols(s, sc);
		fsum_shift(sc, fsum_top(d) - stop);
		fsum_cols(d, dc);
		for (int k = 0; k < 3; k++)
			dc[k] += sc[k];
		fsum_set_cols(d, dc);
	}
	d->n = (int64) (((uint64) d->n & ~(SIFT_AGG_FSUM_COUNT_MASK | SIFT_AGG_FSUM_FLAG_MASK)) | (uint64) n | flags);
}

/* a plain double sum of count numbers (a device's partial result) as a state: the sum of no number is no +0.0 */
static inline AggAcc
fsum_of_double(double sum, int64 count)
{
	AggAcc		a = {.n = count};

	if (count > 0)
		fsum_put(&a, sum);
	return a;
}

/* whether the sum may be past the range of a float8, or of a float4: only then is its value worth computing before it is asked for */
static inline bool
fsum_may_overflow(const AggAcc *a, bool float4)
{
	return fsum_top(a) >= (float4 ? SIFT_AGG_FSUM_F4_SAFE_TOP : SIFT_AGG_FSUM_F8_SAFE_TOP);
}

/* the sum as the double nearest to what the three bins hold */
static inline double
fsum_value_unchecked(const AggAcc *a)
{
	const unsigned flags = fsum_flags(a);
	int64		c[3];
	__int128	t;

	if (flags & SIFT_AGG_FSUM_NAN)
		return fsum_nan_sum(a);
	if ((flags & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF)) == (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF))
		return sift_f8_inf_nan();
	if (flags & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF))
		return (flags & SIFT_AGG_FSUM_PINF) ? INFINITY : -INFINITY;
	if (fsum_top(a) < 0)
		return (flags & SIFT_AGG_FSUM_POS_ZERO) ? 0.0 : -0.0;
	fsum_cols(a, c);
	t = ((__int128) c[0] << (2 * SIFT_AGG_FSUM_BITS)) + ((__int128) c[1] << SIFT_AGG_FSUM_BITS) + c[2];
	return ldexp((double) t, SIFT_AGG_FSUM_BITS * (fsum_top(a) - 2) - 1074);
}

static inline double
fsum_value(const AggAcc *a)
{
	const double sum = fsum_value_unchecked(a);
	if (isinf(sum) && !(fsum_flags(a) & (SIFT_AGG_FSUM_PINF | SIFT_AGG_FSUM_NINF)))
		float_overflow_error();
	return sum;
}

#endif							/* SIFT_AGG_FSUM_H */
