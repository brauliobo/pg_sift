/*
 * col/f2/cube/extrema_wire.h - compact wire codec for SIFT_SCUBE_EXTREMA_COUNTS.
 * Portable.
 */
#ifndef SIFT_COL_SCOPE_EXTREMA_WIRE_H
#define SIFT_COL_SCOPE_EXTREMA_WIRE_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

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
	if (a->shape.minmax)
		for (uint32 i = 0; i < a->shape.ndims + a->shape.nrollups; i++)
		{
			const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];

			for (uint32 g = 0; g < d->ngroups; g++)
			{
				char	   *rec = sift_dim_rec(&a->shape, d, g);
				const SiftScopeGroupM *gm = sift_rec_m(rec, d->nk);
				const SiftScopeGroupExt *ge = sift_rec_ext(&a->shape, rec, d->nk);

				for (uint32 m = 0; m < a->shape.nmeas; m++)
					if (gm[m].nn > 0 && (ge[m].min_cnt == 0 || ge[m].max_cnt == 0))
						return false;
			}
		}
	return true;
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
	uint64		min_mask = 0, max_mask = 0;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (a->row_count <= l->nnull || (l->zflags & SIFT_SLA_SKIP) ||
			sift_scope_meas_cmp_shape(&a->shape, m, l->min, l->max) == 0)
			continue;
		if (l->min_cnt >= 2)
			min_mask |= UINT64CONST(1) << m;
		if (l->max_cnt >= 2)
			max_mask |= UINT64CONST(1) << m;
	}
	wire_put_var(out, min_mask);
	wire_put_var(out, max_mask);
	for (int side = 0; side < 2; side++)
	{
		const uint64 mask = side == 0 ? min_mask : max_mask;

		for (uint32 m = 0; m < a->shape.nmeas; m++)
			if ((mask >> m) & 1)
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
	const uint64 min_mask = wire_get_var(c);
	const uint64 max_mask = wire_get_var(c);
	uint64		nonconst = 0;

	if (c->bad)
		return;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &a->leaf[m];
		const uint64 nn = a->row_count >= l->nnull ? a->row_count - l->nnull : 0;

		if (nn == 0 || (l->zflags & SIFT_SLA_SKIP))
			continue;
		if (sift_scope_meas_cmp_shape(&a->shape, m, l->min, l->max) == 0)
			l->min_cnt = l->max_cnt = nn;
		else
		{
			nonconst |= UINT64CONST(1) << m;
			l->min_cnt = l->max_cnt = 1;
		}
	}
	if ((min_mask | max_mask) & ~nonconst)
	{
		c->bad = true;
		return;
	}
	for (int side = 0; side < 2 && !c->bad; side++)
	{
		const uint64 mask = side == 0 ? min_mask : max_mask;

		for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
			if ((mask >> m) & 1)
			{
				uint64		v = wire_get_cnt_p2(c);

				if (side == 0)
					a->leaf[m].min_cnt = v;
				else
					a->leaf[m].max_cnt = v;
			}
	}
	for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
		if ((nonconst >> m) & 1)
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
				ext->min_cnt = ext->max_cnt = nn;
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
		ext->min_cnt = ((bits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) ? wire_get_cnt_p2(c) : 1;
		ext->max_cnt = ((bits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) ? wire_get_cnt_p2(c) : 1;
		if (!c->bad && (ext->min_cnt > nn || ext->max_cnt > nn - ext->min_cnt))
			c->bad = true;
		k++;
	}
	if (bits != sbuf)
		pfree(bits);
}

#endif							/* SIFT_COL_SCOPE_EXTREMA_WIRE_H */
