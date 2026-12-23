/*
 * col/f2/cube/extrema_wire.h - compact wire codec for SIFT_SCUBE_EXTREMA_COUNTS.
 * Portable.
 */
#ifndef SIFT_COL_SCOPE_EXTREMA_WIRE_H
#define SIFT_COL_SCOPE_EXTREMA_WIRE_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

#define SIFT_EXT_WIRE_COUNTS	1U
#define SIFT_EXT_WIRE_TOP2		2U
#define SIFT_EXT_WIRE_TOP2_FULL	4U
#define SIFT_EXT_TOP2_MAX_CNT	1U
#ifndef SIFT_EXT_TOP2_MIN_ROWS
#define SIFT_EXT_TOP2_MIN_ROWS	128U
#endif

static inline uint32
sift_ext_top2_min_rows(uint8 ext_mode)
{
	return (ext_mode & SIFT_EXT_WIRE_TOP2_FULL) != 0 ? 2U : SIFT_EXT_TOP2_MIN_ROWS;
}

static inline uint8
sift_ext_wire_mode(uint16 flags)
{
	return (uint8) (((flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 ? SIFT_EXT_WIRE_COUNTS : 0U) |
					((flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 ? SIFT_EXT_WIRE_TOP2 : 0U));
}

static inline bool
ext_want_top2_bound(uint64 cnt, uint64 cnt2)
{
	return cnt > 0 && cnt <= SIFT_EXT_TOP2_MAX_CNT && cnt2 > 0;
}

static inline bool
cube_dims_any_ext(const SiftScopeCubeAcc *a, bool check_top2, uint32 top2_min)
{
	if (!a->shape.minmax)
		return false;
	for (uint32 i = 0; i < a->shape.ndims + a->shape.nrollups; i++)
	{
		const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];

		for (uint32 g = 0; g < d->ngroups; g++)
		{
			char	   *rec = sift_dim_rec(&a->shape, d, g);
			const SiftScopeGroupM *gm = sift_rec_m(rec, d->nk);
			const SiftScopeGroupExt *ge = sift_rec_ext(&a->shape, rec, d->nk);

			for (uint32 m = 0; m < a->shape.nmeas; m++)
				if (check_top2 ?
					(gm[m].nn >= top2_min &&
					 (ext_want_top2_bound(ge[m].min_cnt, sift_ext_pack_cnt(ge[m].min2_pack)) ||
					  ext_want_top2_bound(ge[m].max_cnt, sift_ext_pack_cnt(ge[m].max2_pack)))) :
					(gm[m].nn > 0 && (ge[m].min_cnt == 0 || ge[m].max_cnt == 0)))
					return true;
		}
	}
	return false;
}

static inline bool
cube_has_ext_top2(const SiftScopeCubeAcc *a, uint32 top2_min)
{
	if (top2_min == 0 || a->row_count < top2_min)
		return false;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (a->row_count < l->nnull + top2_min || (l->zflags & SIFT_SLA_SKIP) ||
			sift_mm_test(a->shape.float_meas, m))
			continue;
		if (ext_want_top2_bound(l->min_cnt, sift_ext_pack_cnt(l->min2_pack)) ||
			ext_want_top2_bound(l->max_cnt, sift_ext_pack_cnt(l->max2_pack)))
			return true;
	}
	return cube_dims_any_ext(a, true, top2_min);
}

static inline bool
cube_has_exact_counts(const SiftScopeCubeAcc *a)
{
	if (a->row_count == 0)
		return false;
	if (a->has_time && (a->time_nn == 0 || a->time_min_cnt == 0 || a->time_max_cnt == 0))
		return false;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (a->row_count > l->nnull && !(l->zflags & SIFT_SLA_SKIP) && (l->min_cnt == 0 || l->max_cnt == 0))
			return false;
	}
	return !cube_dims_any_ext(a, false, 0);
}

static inline uint64
wire_get_cnt_p2(WireCur *c)
{
	uint64		v = wire_get_var(c);

	if (c->bad || v > UINT64_MAX - 2)
	{
		c->bad = true;
		return 0;
	}
	return v + 2;
}

static inline void
put_time_counts(StringInfo out, const SiftScopeCubeAcc *a)
{
	if (!a->has_time)
		return;
	wire_put_var(out, a->time_nn);
	if (a->time_min != a->time_max)
	{
		const uint8 tm = (a->time_min_cnt >= 2 ? 1 : 0) | (a->time_max_cnt >= 2 ? 2 : 0);

		wire_put_u8(out, tm);
		if (tm & 1)
			wire_put_var(out, a->time_min_cnt - 2);
		if (tm & 2)
			wire_put_var(out, a->time_max_cnt - 2);
	}
}

static inline void
get_time_counts(WireCur *c, SiftScopeCubeAcc *a)
{
	uint8		tm;

	if (!a->has_time)
		return;
	a->time_nn = wire_get_var(c);
	if (c->bad || a->time_nn == 0 || a->time_nn > a->row_count)
	{
		c->bad = true;
		return;
	}
	if (a->time_min == a->time_max)
	{
		a->time_min_cnt = a->time_max_cnt = a->time_nn;
		return;
	}
	tm = wire_get_u8(c);
	if (c->bad || (tm & ~3U))
	{
		c->bad = true;
		return;
	}
	a->time_min_cnt = (tm & 1) ? wire_get_cnt_p2(c) : 1;
	a->time_max_cnt = (tm & 2) ? wire_get_cnt_p2(c) : 1;
	if (!c->bad && (a->time_min_cnt > a->time_nn || a->time_max_cnt > a->time_nn - a->time_min_cnt))
		c->bad = true;
}

static inline void
put_leaf_ext_counts(StringInfo out, const SiftScopeCubeAcc *a)
{
	SiftMeasMask min_mask = SIFT_MM_ZERO, max_mask = SIFT_MM_ZERO;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (a->row_count <= l->nnull || (l->zflags & SIFT_SLA_SKIP) ||
			sift_scope_meas_cmp_shape(&a->shape, m, l->min, l->max) == 0)
			continue;
		if (l->min_cnt >= 2)
			sift_mm_set(&min_mask, m);
		if (l->max_cnt >= 2)
			sift_mm_set(&max_mask, m);
	}
	wire_put_mm(out, min_mask, a->shape.nmeas);
	wire_put_mm(out, max_mask, a->shape.nmeas);
	for (int side = 0; side < 2; side++)
	{
		const SiftMeasMask mask = side == 0 ? min_mask : max_mask;

		for (uint32 m = 0; m < a->shape.nmeas; m++)
			if (sift_mm_test(mask, m))
			{
				SiftScopeLeafAgg empty;
				const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

				wire_put_var(out, (side == 0 ? l->min_cnt : l->max_cnt) - 2);
			}
	}
}

static inline void
get_leaf_ext_counts(WireCur *c, SiftScopeCubeAcc *a)
{
	const SiftMeasMask min_mask = wire_get_mm(c, a->shape.nmeas);
	const SiftMeasMask max_mask = wire_get_mm(c, a->shape.nmeas);
	SiftMeasMask nonconst = SIFT_MM_ZERO;

	if (c->bad)
		return;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &a->leaf[m];
		const uint64 nn = a->row_count >= l->nnull ? a->row_count - l->nnull : 0;

		if (nn == 0 || (l->zflags & SIFT_SLA_SKIP))
			continue;
		if (sift_scope_meas_cmp_shape(&a->shape, m, l->min, l->max) == 0)
			l->min_cnt = l->max_cnt = nn <= UINT32_MAX ? (uint32) nn : 0;
		else
		{
			sift_mm_set(&nonconst, m);
			l->min_cnt = l->max_cnt = 1;
		}
	}
	if (sift_mm_any(sift_mm_andnot(sift_mm_or(min_mask, max_mask), nonconst)))
	{
		c->bad = true;
		return;
	}
	for (int side = 0; side < 2 && !c->bad; side++)
	{
		const SiftMeasMask mask = side == 0 ? min_mask : max_mask;

		for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
			if (sift_mm_test(mask, m))
			{
				uint64		v = wire_get_cnt_p2(c);

				if (v > UINT32_MAX)
				{
					c->bad = true;
					break;
				}
				if (side == 0)
					a->leaf[m].min_cnt = (uint32) v;
				else
					a->leaf[m].max_cnt = (uint32) v;
			}
	}
	for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
		if (sift_mm_test(nonconst, m))
		{
			const uint64 nn = a->row_count - a->leaf[m].nnull;

			if (a->leaf[m].min_cnt > nn || a->leaf[m].max_cnt > nn - a->leaf[m].min_cnt)
				c->bad = true;
		}
}

static inline uint32
dim_ext_nonconst(const SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m, bool fill_const)
{
	uint32		nnc = 0;

	for (uint32 g = 0; g < d->ngroups; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const uint64 nn = sift_rec_m(rec, d->nk)[m].nn;
		SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;

		if (nn == 0)
			continue;
		if (sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
		{
			if (fill_const)
				ext->min_cnt = ext->max_cnt = nn <= UINT32_MAX ? (uint32) nn : 0;
			continue;
		}
		nnc++;
	}
	return nnc;
}

static inline void
put_dim_ext_counts(StringInfo out, const SiftScopeCubeAcc *a, const SiftScopeDim *d, uint32 m)
{
	const uint32 nnc = dim_ext_nonconst(a, (SiftScopeDim *) d, m, false);
	uint32		nbytes, k = 0;
	uint8		sbuf[64], *bits;

	if (nnc == 0)
		return;
	nbytes = (nnc * 2 + 7) / 8;
	bits = nbytes <= sizeof(sbuf) ? sbuf : palloc(nbytes);
	memset(bits, 0, nbytes);
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;

		if (!sift_rec_m(rec, d->nk)[m].nn || sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
			continue;
		if (ext->min_cnt >= 2)
			bits[(k * 2) >> 3] |= (uint8) (1U << ((k * 2) & 7));
		if (ext->max_cnt >= 2)
			bits[(k * 2 + 1) >> 3] |= (uint8) (1U << ((k * 2 + 1) & 7));
		k++;
	}
	appendBinaryStringInfo(out, (char *) bits, nbytes);
	if (bits != sbuf)
		pfree(bits);
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;

		if (!sift_rec_m(rec, d->nk)[m].nn || sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
			continue;
		if (ext->min_cnt >= 2)
			wire_put_var(out, ext->min_cnt - 2);
		if (ext->max_cnt >= 2)
			wire_put_var(out, ext->max_cnt - 2);
	}
}

static inline void
get_dim_ext_counts(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m)
{
	const uint32 nnc = dim_ext_nonconst(a, d, m, true);
	uint32		nbytes, k = 0;
	uint8		sbuf[64], *bits;

	if (nnc == 0)
		return;
	nbytes = (nnc * 2 + 7) / 8;
	bits = nbytes <= sizeof(sbuf) ? sbuf : palloc(nbytes);
	wire_get_bytes(c, bits, nbytes);
	for (uint32 g = 0; g < d->ngroups && !c->bad; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const uint64 nn = sift_rec_m(rec, d->nk)[m].nn;
		SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;

		if (nn == 0 || sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
			continue;
		{
			uint64		lo = ((bits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) ? wire_get_cnt_p2(c) : 1;
			uint64		hi = ((bits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) ? wire_get_cnt_p2(c) : 1;

			if (!c->bad && (lo > UINT32_MAX || hi > UINT32_MAX || lo > nn || hi > nn - lo))
				c->bad = true;
			ext->min_cnt = (uint32) lo;
			ext->max_cnt = (uint32) hi;
		}
		k++;
	}
	if (bits != sbuf)
		pfree(bits);
}

static inline void
put_top2_pack(StringInfo out, uint32 pack)
{
	wire_put_var(out, sift_ext_pack_delta(pack));
	wire_put_var(out, (uint64) sift_ext_pack_cnt(pack) - 1);
}

static inline void
get_top2_pack(WireCur *c, uint64 max_cnt2, uint32 *pack)
{
	uint64		d = wire_get_var(c);
	uint64		v = wire_get_var(c);

	if (c->bad || d == 0 || d > SIFT_EXT_TOP2_DELTA_MAX || v >= SIFT_EXT_TOP2_CNT_SAT ||
		(v + 1 < SIFT_EXT_TOP2_CNT_SAT && v + 1 > max_cnt2))
	{
		c->bad = true;
		return;
	}
	*pack = sift_ext_pack_make((uint32) d, (uint8) (v + 1));
}

static inline void
put_leaf_ext_top2(StringInfo out, const SiftScopeCubeAcc *a, uint32 top2_min)
{
	SiftMeasMask min2_mask = SIFT_MM_ZERO, max2_mask = SIFT_MM_ZERO;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (a->row_count < l->nnull + top2_min || (l->zflags & SIFT_SLA_SKIP) ||
			sift_mm_test(a->shape.float_meas, m) ||
			sift_scope_meas_cmp_shape(&a->shape, m, l->min, l->max) == 0)
			continue;
		if (ext_want_top2_bound(l->min_cnt, sift_ext_pack_cnt(l->min2_pack)))
			sift_mm_set(&min2_mask, m);
		if (ext_want_top2_bound(l->max_cnt, sift_ext_pack_cnt(l->max2_pack)))
			sift_mm_set(&max2_mask, m);
	}
	wire_put_mm(out, min2_mask, a->shape.nmeas);
	wire_put_mm(out, max2_mask, a->shape.nmeas);
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (sift_mm_test(min2_mask, m))
			put_top2_pack(out, l->min2_pack);
		if (sift_mm_test(max2_mask, m))
			put_top2_pack(out, l->max2_pack);
	}
}

static inline void
get_leaf_ext_top2(WireCur *c, SiftScopeCubeAcc *a)
{
	const SiftMeasMask min2_mask = wire_get_mm(c, a->shape.nmeas);
	const SiftMeasMask max2_mask = wire_get_mm(c, a->shape.nmeas);

	if (c->bad)
		return;
	for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
	{
		SiftScopeLeafAgg *l = &a->leaf[m];
		const uint64 nn = a->row_count >= l->nnull ? a->row_count - l->nnull : 0;

		if (sift_mm_test(min2_mask, m))
			get_top2_pack(c, nn >= l->min_cnt ? nn - l->min_cnt : 0, &l->min2_pack);
		if (sift_mm_test(max2_mask, m))
			get_top2_pack(c, nn >= l->max_cnt ? nn - l->max_cnt : 0, &l->max2_pack);
	}
}

static inline void
put_dim_ext_top2(StringInfo out, const SiftScopeCubeAcc *a, const SiftScopeDim *d, uint32 m, uint32 top2_min)
{
	uint32		n = 0, prev_g = 0;

	if (sift_mm_test(a->shape.float_meas, m))
	{
		wire_put_var(out, 0);
		return;
	}
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;

		if (sift_rec_m(rec, d->nk)[m].nn < top2_min || sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
			continue;
		if (ext_want_top2_bound(ext->min_cnt, sift_ext_pack_cnt(ext->min2_pack)) ||
			ext_want_top2_bound(ext->max_cnt, sift_ext_pack_cnt(ext->max2_pack)))
			n++;
	}
	wire_put_var(out, n);
	if (n == 0)
		return;
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, d->nk) + m;
		uint8		sb;

		if (sift_rec_m(rec, d->nk)[m].nn < top2_min || sift_scope_meas_cmp_shape(&a->shape, m, ext->min, ext->max) == 0)
			continue;
		sb = (ext_want_top2_bound(ext->min_cnt, sift_ext_pack_cnt(ext->min2_pack)) ? 1U : 0U) |
			(ext_want_top2_bound(ext->max_cnt, sift_ext_pack_cnt(ext->max2_pack)) ? 2U : 0U);
		if (sb == 0)
			continue;
		wire_put_var(out, g - prev_g);
		prev_g = g;
		wire_put_u8(out, sb);
		if (sb & 1U)
			put_top2_pack(out, ext->min2_pack);
		if (sb & 2U)
			put_top2_pack(out, ext->max2_pack);
	}
}

static inline void
get_dim_ext_top2(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m)
{
	const uint64 n = wire_get_var(c);
	uint64		g = 0;

	if (c->bad || n > d->ngroups)
	{
		c->bad = true;
		return;
	}
	for (uint64 k = 0; k < n && !c->bad; k++)
	{
		uint64		dg = wire_get_var(c);
		uint8		sb = wire_get_u8(c);
		char	   *rec;
		uint64		nn;
		SiftScopeGroupExt *ext;

		g += dg;
		if (c->bad || g >= d->ngroups || (sb & ~3U) != 0 || sb == 0)
		{
			c->bad = true;
			return;
		}
		rec = sift_dim_rec(&a->shape, d, (uint32) g);
		nn = sift_rec_m(rec, d->nk)[m].nn;
		ext = sift_rec_ext(&a->shape, rec, d->nk) + m;
		if (sb & 1U)
			get_top2_pack(c, nn >= ext->min_cnt ? nn - ext->min_cnt : 0, &ext->min2_pack);
		if (sb & 2U)
			get_top2_pack(c, nn >= ext->max_cnt ? nn - ext->max_cnt : 0, &ext->max2_pack);
	}
}

#endif							/* SIFT_COL_SCOPE_EXTREMA_WIRE_H */
