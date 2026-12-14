/*
 * col/f2/cube/extrema.h - exact scalar and time extrema multiplicity helpers.
 * Count 0 on a non-empty cell means unknown/saturated (never promoted to exact).
 * Private to col/f2/cube/. Portable.
 */
#ifndef SIFT_COL_SCOPE_EXTREMA_H
#define SIFT_COL_SCOPE_EXTREMA_H

#include "core/cmp.h"
#include "col/f2/cube/meta.h"

static inline int
sift_scope_meas_cmp_shape(const SiftScopeShape *s, uint32 m, int64 x, int64 y)
{
	if (!((s->float_meas >> m) & 1))
		return SIFT_CMP3(x, y);
	else
	{
		double		dx,
					dy;

		memcpy(&dx, &x, sizeof(dx));
		memcpy(&dy, &y, sizeof(dy));
		return sift_f8_cmp(dx, dy);
	}
}

static inline uint64
sift_ext_cnt_add(uint64 a, uint64 b)
{
	uint64		sum;

	if (a == 0 || b == 0 || __builtin_add_overflow(a, b, &sum))
		return 0;
	return sum;
}

static inline bool
sift_ext_sub_bound(bool match, uint64 *dcnt, uint64 scnt)
{
	if (!match)
		return false;
	if (*dcnt > 0 && scnt > 0 && *dcnt > scnt)
	{
		*dcnt -= scnt;
		return false;
	}
	*dcnt = 0;
	return true;
}

static inline void
sift_ext_merge(const SiftScopeShape *s, uint32 m, bool dst_has, bool src_has,
			   int64 *dmin, int64 *dmax, uint64 *dmin_c, uint64 *dmax_c,
			   int64 smin, int64 smax, uint64 smin_c, uint64 smax_c)
{
	if (!src_has)
		return;
	if (!dst_has)
	{
		*dmin = smin;
		*dmax = smax;
		*dmin_c = smin_c;
		*dmax_c = smax_c;
		return;
	}
	{
		const int	cmin = sift_scope_meas_cmp_shape(s, m, smin, *dmin);
		const int	cmax = sift_scope_meas_cmp_shape(s, m, smax, *dmax);

		if (cmin < 0)
		{
			*dmin = smin;
			*dmin_c = smin_c;
		}
		else if (cmin == 0)
			*dmin_c = sift_ext_cnt_add(*dmin_c, smin_c);
		if (cmax > 0)
		{
			*dmax = smax;
			*dmax_c = smax_c;
		}
		else if (cmax == 0)
			*dmax_c = sift_ext_cnt_add(*dmax_c, smax_c);
	}
}

static inline void
sift_ext_add_one(const SiftScopeShape *s, uint32 m, bool first, int64 v,
				 int64 *minp, int64 *maxp, uint64 *min_c, uint64 *max_c)
{
	sift_ext_merge(s, m, !first, true, minp, maxp, min_c, max_c, v, v, 1, 1);
}

static inline bool
sift_ext_sub(const SiftScopeShape *s, uint32 m, bool src_has, uint64 rem_nn,
			 int64 *dmin, int64 *dmax, uint64 *dmin_c, uint64 *dmax_c,
			 int64 smin, int64 smax, uint64 smin_c, uint64 smax_c)
{
	bool		lost = false;

	if (!src_has)
		return false;
	if (rem_nn == 0)
	{
		*dmin = *dmax = 0;
		*dmin_c = *dmax_c = 0;
		return false;
	}
	lost |= sift_ext_sub_bound(sift_scope_meas_cmp_shape(s, m, smin, *dmin) == 0, dmin_c, smin_c);
	lost |= sift_ext_sub_bound(sift_scope_meas_cmp_shape(s, m, smax, *dmax) == 0, dmax_c, smax_c);
	return lost;
}

static inline void
sift_time_merge(bool *has_time, int64 *tmin, int64 *tmax, uint64 *tnn, uint64 *tmin_c, uint64 *tmax_c,
				bool shas, int64 smin, int64 smax, uint64 snn, uint64 smin_c, uint64 smax_c)
{
	if (!shas)
		return;
	if (!*has_time)
	{
		*has_time = true;
		*tmin = smin;
		*tmax = smax;
		*tnn = snn;
		*tmin_c = smin_c;
		*tmax_c = smax_c;
		return;
	}
	*tnn = sift_ext_cnt_add(*tnn, snn);
	if (smin < *tmin)
	{
		*tmin = smin;
		*tmin_c = smin_c;
	}
	else if (smin == *tmin)
		*tmin_c = sift_ext_cnt_add(*tmin_c, smin_c);
	if (smax > *tmax)
	{
		*tmax = smax;
		*tmax_c = smax_c;
	}
	else if (smax == *tmax)
		*tmax_c = sift_ext_cnt_add(*tmax_c, smax_c);
}

static inline void
sift_time_add_one(bool *has_time, int64 *tmin, int64 *tmax, uint64 *tnn, uint64 *tmin_c, uint64 *tmax_c, int64 t)
{
	sift_time_merge(has_time, tmin, tmax, tnn, tmin_c, tmax_c, true, t, t, 1, 1, 1);
}

static inline bool
sift_time_sub(bool *has_time, int64 *tmin, int64 *tmax, uint64 *tnn, uint64 *tmin_c, uint64 *tmax_c,
			  bool shas, int64 smin, int64 smax, uint64 snn, uint64 smin_c, uint64 smax_c, uint64 rem_rows)
{
	bool		lost = false;

	if (!shas || !*has_time)
		return false;
	if (rem_rows == 0 || (*tnn > 0 && snn > 0 && *tnn <= snn))
	{
		*has_time = false;
		*tmin = *tmax = 0;
		*tnn = *tmin_c = *tmax_c = 0;
		return false;
	}
	*tnn = (*tnn > 0 && snn > 0) ? (*tnn - snn) : 0;
	lost |= sift_ext_sub_bound(smin == *tmin, tmin_c, smin_c);
	lost |= sift_ext_sub_bound(smax == *tmax, tmax_c, smax_c);
	return lost;
}

#endif							/* SIFT_COL_SCOPE_EXTREMA_H */
