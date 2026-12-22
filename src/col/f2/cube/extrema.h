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

#define SIFT_EXT_TOP2_DELTA_MAX	UINT32_C(0x00FFFFFF)
#define SIFT_EXT_TOP2_CNT_SAT	UINT8_MAX

static inline uint8
sift_ext_pack_cnt(uint32 p)
{
	return (uint8) (p >> 24);
}

static inline uint32
sift_ext_pack_delta(uint32 p)
{
	return p & SIFT_EXT_TOP2_DELTA_MAX;
}

static inline uint32
sift_ext_pack_make(uint32 delta, uint8 cnt)
{
	if (cnt == 0 || delta == 0 || delta > SIFT_EXT_TOP2_DELTA_MAX)
		return 0;
	return ((uint32) cnt << 24) | delta;
}

static inline uint32
sift_ext_cnt32_add(uint64 a, uint64 b)
{
	uint64		sum = sift_ext_cnt_add(a, b);

	return sum <= UINT32_MAX ? (uint32) sum : 0;
}

static inline uint8
sift_ext_cnt8_from(uint64 a)
{
	if (a == 0)
		return 0;
	return a >= SIFT_EXT_TOP2_CNT_SAT ? SIFT_EXT_TOP2_CNT_SAT : (uint8) a;
}

static inline uint8
sift_ext_cnt8_add(uint8 a, uint64 b)
{
	if (a == 0 || b == 0)
		return 0;
	if (a == SIFT_EXT_TOP2_CNT_SAT || b >= SIFT_EXT_TOP2_CNT_SAT || (uint64) a + b >= SIFT_EXT_TOP2_CNT_SAT)
		return SIFT_EXT_TOP2_CNT_SAT;
	return (uint8) ((uint64) a + b);
}

static inline uint32
sift_ext_pack_from(int dir, int64 primary, int64 runner, uint8 cnt)
{
	uint64		d;

	if (cnt == 0)
		return 0;
	d = dir > 0 ? (uint64) primary - (uint64) runner : (uint64) runner - (uint64) primary;
	if (d == 0 || d > SIFT_EXT_TOP2_DELTA_MAX)
		return 0;
	return ((uint32) cnt << 24) | (uint32) d;
}

static inline void
sift_ext_merge_side2(const SiftScopeShape *s, uint32 m, int dir, bool dst_single, bool src_single,
					 int64 *d1, uint32 *dc1, uint32 *dp2,
					 int64 s1, uint32 sc1, uint32 sp2)
{
	const bool	is_flt = ((s->float_meas >> m) & 1) != 0;
	const int	c = dir * sift_scope_meas_cmp_shape(s, m, s1, *d1);

	if (is_flt)
	{
		*dp2 = 0;
		if (c > 0)
		{
			*d1 = s1;
			*dc1 = sc1;
		}
		else if (c == 0)
			*dc1 = sift_ext_cnt32_add(*dc1, sc1);
		return;
	}
	{
		const uint8 dc2 = sift_ext_pack_cnt(*dp2);
		const uint8 sc2 = sift_ext_pack_cnt(sp2);
		const bool	dst_has2 = dc2 > 0;
		const bool	dst_known2 = dst_has2 || dst_single;
		const bool	src_has2 = sc2 > 0;
		const bool	src_known2 = src_has2 || src_single;
		const int64 d2v = dst_has2 ? (dir > 0 ? (int64) ((uint64) *d1 - sift_ext_pack_delta(*dp2)) : (int64) ((uint64) *d1 + sift_ext_pack_delta(*dp2))) : 0;
		const int64 s2v = src_has2 ? (dir > 0 ? (int64) ((uint64) s1 - sift_ext_pack_delta(sp2)) : (int64) ((uint64) s1 + sift_ext_pack_delta(sp2))) : 0;

		if (c > 0)
		{
			int64		old_d1 = *d1;
			uint32		old_dc1 = *dc1;

			*d1 = s1;
			*dc1 = sc1;
			if (!src_known2)
				*dp2 = 0;
			else if (!src_has2)
				*dp2 = sift_ext_pack_from(dir, s1, old_d1, sift_ext_cnt8_from(old_dc1));
			else
			{
				const int	c2 = dir * SIFT_CMP3(s2v, old_d1);

				if (c2 > 0)
					*dp2 = sp2;
				else if (c2 == 0)
					*dp2 = sift_ext_pack_from(dir, s1, s2v, sift_ext_cnt8_add(sc2, old_dc1));
				else
					*dp2 = sift_ext_pack_from(dir, s1, old_d1, sift_ext_cnt8_from(old_dc1));
			}
		}
		else if (c == 0)
		{
			*dc1 = sift_ext_cnt32_add(*dc1, sc1);
			if (!dst_known2 || !src_known2 || (!dst_has2 && !src_has2))
				*dp2 = 0;
			else if (!dst_has2)
				*dp2 = sp2;
			else if (src_has2)
			{
				const int	c2 = dir * SIFT_CMP3(s2v, d2v);

				if (c2 > 0)
					*dp2 = sp2;
				else if (c2 == 0)
					*dp2 = sift_ext_pack_make(sift_ext_pack_delta(*dp2), sift_ext_cnt8_add(dc2, sc2));
			}
		}
		else
		{
			if (!dst_known2)
				*dp2 = 0;
			else if (!dst_has2)
				*dp2 = sift_ext_pack_from(dir, *d1, s1, sift_ext_cnt8_from(sc1));
			else
			{
				const int	c2 = dir * SIFT_CMP3(s1, d2v);

				if (c2 > 0)
					*dp2 = sift_ext_pack_from(dir, *d1, s1, sift_ext_cnt8_from(sc1));
				else if (c2 == 0)
					*dp2 = sift_ext_pack_make(sift_ext_pack_delta(*dp2), sift_ext_cnt8_add(dc2, sc1));
			}
		}
	}
}

static inline void
sift_ext_merge2(const SiftScopeShape *s, uint32 m, bool dst_has, bool src_has,
				int64 *dmin, int64 *dmax, uint32 *dmin_c, uint32 *dmax_c,
				uint32 *dmin2_p, uint32 *dmax2_p,
				int64 smin, int64 smax, uint32 smin_c, uint32 smax_c,
				uint32 smin2_p, uint32 smax2_p)
{
	if (!src_has)
		return;
	if (!dst_has)
	{
		*dmin = smin;
		*dmax = smax;
		*dmin_c = smin_c;
		*dmax_c = smax_c;
		*dmin2_p = smin2_p;
		*dmax2_p = smax2_p;
		return;
	}
	{
		const bool	dst_single = sift_scope_meas_cmp_shape(s, m, *dmin, *dmax) == 0;
		const bool	src_single = sift_scope_meas_cmp_shape(s, m, smin, smax) == 0;

		sift_ext_merge_side2(s, m, -1, dst_single, src_single, dmin, dmin_c, dmin2_p, smin, smin_c, smin2_p);
		sift_ext_merge_side2(s, m, 1, dst_single, src_single, dmax, dmax_c, dmax2_p, smax, smax_c, smax2_p);
	}
}

static inline void
sift_ext_add_one2(const SiftScopeShape *s, uint32 m, bool first, int64 v,
				  int64 *minp, int64 *maxp, uint32 *min_c, uint32 *max_c,
				  uint32 *min2_p, uint32 *max2_p)
{
	sift_ext_merge2(s, m, !first, true, minp, maxp, min_c, max_c, min2_p, max2_p,
					v, v, 1, 1, 0, 0);
}

static inline bool
sift_ext_sub_side2(const SiftScopeShape *s, uint32 m, int dir,
				   int64 *d1, uint32 *dc1, uint32 *dp2,
				   int64 s1, uint32 sc1, uint32 sp2, int64 s_other)
{
	const bool	is_flt = ((s->float_meas >> m) & 1) != 0;
	const int	c = dir * sift_scope_meas_cmp_shape(s, m, s1, *d1);

	if (is_flt)
	{
		*dp2 = 0;
		if (c != 0)
			return false;
		if (*dc1 > 0 && sc1 > 0 && *dc1 > sc1)
		{
			*dc1 -= sc1;
			return false;
		}
		*dc1 = 0;
		return true;
	}
	{
		const uint8 dc2 = sift_ext_pack_cnt(*dp2);
		const uint8 sc2 = sift_ext_pack_cnt(sp2);
		const int64 d2v = dc2 > 0 ? (dir > 0 ? (int64) ((uint64) *d1 - sift_ext_pack_delta(*dp2)) : (int64) ((uint64) *d1 + sift_ext_pack_delta(*dp2))) : 0;
		const int64 s2v = sc2 > 0 ? (dir > 0 ? (int64) ((uint64) s1 - sift_ext_pack_delta(sp2)) : (int64) ((uint64) s1 + sift_ext_pack_delta(sp2))) : 0;

		if (c != 0)
		{
			if (dc2 > 0)
			{
				const int	c2 = dir * SIFT_CMP3(s1, d2v);

				if (c2 == 0)
				{
					if (dc2 == SIFT_EXT_TOP2_CNT_SAT)
					{
						if (sc1 == 0 || sc1 >= SIFT_EXT_TOP2_CNT_SAT)
							*dp2 = 0;
					}
					else if (sc1 > 0 && (uint32) dc2 > sc1)
						*dp2 = sift_ext_pack_make(sift_ext_pack_delta(*dp2), (uint8) (dc2 - sc1));
					else
						*dp2 = 0;
				}
				else if (c2 > 0 && dir * SIFT_CMP3(s_other, d2v) <= 0)
					*dp2 = 0;
			}
			return false;
		}
		if (*dc1 > 0 && sc1 > 0 && *dc1 > sc1)
		{
			*dc1 -= sc1;
			if (dc2 > 0)
			{
				if (sc2 > 0 && s2v == d2v)
				{
					if (dc2 == SIFT_EXT_TOP2_CNT_SAT)
					{
						if (sc2 >= SIFT_EXT_TOP2_CNT_SAT)
							*dp2 = 0;
					}
					else if (dc2 > sc2)
						*dp2 = sift_ext_pack_make(sift_ext_pack_delta(*dp2), (uint8) (dc2 - sc2));
					else
						*dp2 = 0;
				}
				else if (dir * SIFT_CMP3(s_other, d2v) <= 0)
					*dp2 = 0;
			}
			return false;
		}
		if (*dc1 > 0 && sc1 > 0 && *dc1 == sc1 && dc2 > 0)
		{
			if (dir * SIFT_CMP3(s_other, d2v) > 0)
			{
				*d1 = d2v;
				*dc1 = dc2 == SIFT_EXT_TOP2_CNT_SAT ? 0 : dc2;
				*dp2 = 0;
				return false;
			}
			if (sc2 > 0)
			{
				const int	c2 = dir * SIFT_CMP3(s2v, d2v);

				if (c2 < 0)
				{
					*d1 = d2v;
					*dc1 = dc2 == SIFT_EXT_TOP2_CNT_SAT ? 0 : dc2;
					*dp2 = 0;
					return false;
				}
				if (c2 == 0 && dc2 > sc2)
				{
					*d1 = d2v;
					*dc1 = dc2 == SIFT_EXT_TOP2_CNT_SAT ? 0 : (uint32) (dc2 - sc2);
					*dp2 = 0;
					return false;
				}
			}
		}
		*dc1 = 0;
		*dp2 = 0;
		return true;
	}
}

static inline bool
sift_ext_sub2(const SiftScopeShape *s, uint32 m, bool src_has, uint64 rem_nn,
			  int64 *dmin, int64 *dmax, uint32 *dmin_c, uint32 *dmax_c,
			  uint32 *dmin2_p, uint32 *dmax2_p,
			  int64 smin, int64 smax, uint32 smin_c, uint32 smax_c,
			  uint32 smin2_p, uint32 smax2_p)
{
	bool		lost = false;

	if (!src_has)
		return false;
	if (rem_nn == 0)
	{
		*dmin = *dmax = 0;
		*dmin_c = *dmax_c = *dmin2_p = *dmax2_p = 0;
		return false;
	}
	lost |= sift_ext_sub_side2(s, m, -1, dmin, dmin_c, dmin2_p, smin, smin_c, smin2_p, smax);
	lost |= sift_ext_sub_side2(s, m, 1, dmax, dmax_c, dmax2_p, smax, smax_c, smax2_p, smin);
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
