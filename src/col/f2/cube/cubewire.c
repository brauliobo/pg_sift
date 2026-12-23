/*
 * col/f2/cube/cubewire.c - the bytes of a cube (SiftScopeCubeHeader, then the payload).
 *
 * The payload: the time bounds, optional masks of all-NULL leaves and their float and bin flags, the remaining leaf aggregates, then for each dim and rollup: ngroups, overflow, the keys (delta, varint), the
 * counts, the per-measure non-NULL counts and sums (zigzag varint; the float8 sum as 8 bytes) and, when the cube keeps them, the minimum and
 * maximum of each measure of each group; a rollup first says which dims it is over. The set count ends the payload. Delta-coded ids follow the compressed body with SIFT_SCUBE_DSET_FRAME, inside it on older cubes.
 * A cube of SIFT_SCUBE_LZ4_MIN bytes or more is stored LZ4-compressed when that makes it smaller; the header says so and holds both lengths.
 * Whatever a reader is handed is checked: the lengths, the flags, the counts and that the payload ends where it says.
 */
/* check-memory: allow-allocs the arrays follow the groups of one cube (at most SIFT_SCOPE_DIM_GROUPS a dim) and its sets, not the rows of a table */
#include "core/host.h"
#include "core/bounds.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/wire.h"
#include "col/f2/cube/extrema_wire.h"

static inline bool
is_float(const SiftScopeCubeAcc *a, uint32 m)
{
	return sift_mm_test(a->shape.float_meas, m);
}

static void
put_dim(StringInfo out, const SiftScopeCubeAcc *a, uint32 i, SiftMeasMask wire_bin_meas, uint8 ext_mode)
{
	sift_phase_visit(sift_resource_id(scope_cube_pack, put_dim_visits, count));
	sift_opt_put_dim_sparse(out, a, i, wire_bin_meas, true, ext_mode);
}

static void
put_dsets(StringInfo out, const SiftScopeCubeAcc *a)
{
	for (uint32 d = 0; d < a->shape.ndsets; d++)
		sift_opt_put_one_dset(out, a, d);
}

static SiftMeasMask
put_null_leaves(StringInfo out, const SiftScopeCubeAcc *a)
{
	SiftMeasMask nulls = SIFT_MM_ZERO, floats = SIFT_MM_ZERO, bins = SIFT_MM_ZERO;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (l->nnull != a->row_count || (l->zflags & ~(SIFT_SLA_FLOAT | SIFT_SLA_BINS)))
			continue;
		sift_mm_set(&nulls, m);
		if (l->zflags & SIFT_SLA_FLOAT)
			sift_mm_set(&floats, m);
		if (l->zflags & SIFT_SLA_BINS)
			sift_mm_set(&bins, m);
	}
	if (!sift_mm_any(nulls) ||
		wire_mm_len(nulls, a->shape.nmeas) + wire_mm_len(floats, a->shape.nmeas) + wire_mm_len(bins, a->shape.nmeas) >=
		5 * sift_mm_popcount(nulls) + sizeof(double) * sift_mm_popcount(floats) + 5 * sift_mm_popcount(bins))
		return SIFT_MM_ZERO;
	wire_put_mm(out, nulls, a->shape.nmeas);
	wire_put_mm(out, floats, a->shape.nmeas);
	wire_put_mm(out, bins, a->shape.nmeas);
	return nulls;
}

static SiftMeasMask
get_null_leaves(WireCur *c, const SiftScopeCubeHeader *h, SiftScopeShape *s)
{
	SiftMeasMask nulls, floats, bins;

	if (!(h->flags & SIFT_SCUBE_NULL_LEAVES))
		return SIFT_MM_ZERO;
	nulls = wire_get_mm(c, h->nleaf_aggs);
	floats = wire_get_mm(c, h->nleaf_aggs);
	bins = wire_get_mm(c, h->nleaf_aggs);
	if (!sift_mm_any(nulls) ||
		sift_mm_any(sift_mm_andnot(nulls, sift_mm_low_bits(h->nleaf_aggs))) ||
		sift_mm_any(sift_mm_andnot(sift_mm_or(floats, bins), nulls)))
		c->bad = true;
	s->float_meas = floats;
	s->bin_meas = bins;
	return nulls;
}

static void
get_leaf(WireCur *c, SiftScopeLeafAgg *l, SiftScopeShape *s, uint32 m, SiftMeasMask nulls, uint64 rows, bool float_bits)
{
	if (sift_mm_test(nulls, m))
	{
		l->zflags = sift_scube_leaf_flags(s, m);
		l->nnull = rows;
		return;
	}
	l->zflags = wire_get_u8(c);
	l->nnull = wire_get_var(c);
	sift_opt_get_extrema(c, &l->min, &l->max, float_bits && (l->zflags & SIFT_SLA_FLOAT) != 0);
	l->sum = wire_unzig128(wire_get_var128(c));
	if (l->zflags & SIFT_SLA_FLOAT)
	{
		wire_get_bytes(c, &l->sum_f, sizeof(double));
		sift_mm_set(&s->float_meas, m);
	}
	if (l->zflags & SIFT_SLA_BINS)
	{
		sift_mm_set(&s->bin_meas, m);
		for (int b = 0; b < 5; b++)
			l->bin_n[b] = wire_get_var(c);
	}
}

#define SCUBE_USECS_PER_DAY		INT64CONST(86400000000)

static void
put_time_compact(StringInfo out, const SiftScopeCubeAcc *a)
{
	if (!a->has_time)
	{
		wire_put_u8(out, 0);
		return;
	}
	if (a->time_min % SCUBE_USECS_PER_DAY == 0 && a->time_max % SCUBE_USECS_PER_DAY == 0 &&
		a->time_max >= a->time_min)
	{
		int64		d0 = a->time_min / SCUBE_USECS_PER_DAY;
		int64		d1 = a->time_max / SCUBE_USECS_PER_DAY;

		wire_put_u8(out, 1);
		wire_put_var(out, wire_zig(d0));
		wire_put_var(out, (uint64) (d1 - d0));
		return;
	}
	{
		int64		tb[2] = {a->time_min, a->time_max};

		wire_put_u8(out, 2);
		appendBinaryStringInfo(out, (char *) tb, sizeof(tb));
	}
}

static void
get_time_compact(WireCur *c, bool *has_time, int64 *tmin, int64 *tmax)
{
	uint8		tag = wire_get_u8(c);

	if (c->bad)
		return;
	if (tag == 0)
	{
		*has_time = false;
		*tmin = *tmax = 0;
		return;
	}
	if (tag == 1)
	{
		int64		d0 = wire_unzig(wire_get_var(c));
		uint64		span = wire_get_var(c);
		int64		t0,
					d1,
					t1;

		if (c->bad || span > (uint64) INT64_MAX ||
			__builtin_mul_overflow(d0, SCUBE_USECS_PER_DAY, &t0) ||
			__builtin_add_overflow(d0, (int64) span, &d1) ||
			__builtin_mul_overflow(d1, SCUBE_USECS_PER_DAY, &t1))
		{
			c->bad = true;
			return;
		}
		*has_time = true;
		*tmin = t0;
		*tmax = t1;
		return;
	}
	if (tag == 2)
	{
		int64		tb[2];

		wire_get_bytes(c, tb, sizeof(tb));
		if (c->bad)
			return;
		*has_time = true;
		*tmin = tb[0];
		*tmax = tb[1];
		return;
	}
	c->bad = true;
}

static bool
put_payload(StringInfo out, const SiftScopeCubeAcc *a, SiftMeasMask wire_bin_meas, bool ext_groups, uint8 ext_mode, bool compact_time)
{
	SiftScopeShape s = a->shape;
	int64		tb[2] = {a->time_min, a->time_max};
	SiftMeasMask nulls;

	if (compact_time)
		put_time_compact(out, a);
	else
	{
		wire_put_u8(out, a->has_time);
		appendBinaryStringInfo(out, (char *) tb, sizeof(tb));
	}
	if (ext_mode & SIFT_EXT_WIRE_COUNTS)
		put_time_counts(out, a);
	nulls = put_null_leaves(out, a);
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if (sift_mm_test(nulls, m))
			continue;
		wire_put_u8(out, (uint8) l->zflags);
		wire_put_var(out, l->nnull);
		if (l->zflags & SIFT_SLA_FLOAT)
		{
			appendBinaryStringInfo(out, (char *) &l->min, sizeof(int64));
			appendBinaryStringInfo(out, (char *) &l->max, sizeof(int64));
		}
		else
		{
			wire_put_var(out, wire_zig(l->min));
			wire_put_var(out, wire_zig(l->max));
		}
		wire_put_var128(out, wire_zig128(l->sum));
		if (l->zflags & SIFT_SLA_FLOAT)
			appendBinaryStringInfo(out, (char *) &l->sum_f, sizeof(double));
		if (l->zflags & SIFT_SLA_BINS)
			for (int b = 0; b < 5; b++)
				wire_put_var(out, l->bin_n[b]);
	}
	if (ext_mode & SIFT_EXT_WIRE_COUNTS)
		put_leaf_ext_counts(out, a);
	if (ext_mode & SIFT_EXT_WIRE_TOP2)
		put_leaf_ext_top2(out, a, sift_ext_top2_min_rows(ext_mode));
	if (!ext_groups)
		for (uint32 i = 0; i < s.ndims + s.nrollups; i++)
			put_dim(out, a, i, wire_bin_meas, ext_mode);
	if (s.ndsets > 0)
		wire_put_u8(out, s.ndsets);
	return sift_mm_any(nulls);
}

void
sift_scube_write_ex(StringInfo out, const SiftScopeCubeAcc *a, SiftOptWriters *opt, uint32 top2_min_rows)
{
	SiftScopeCubeHeader h = {0};
	StringInfoData raw;
	const char *body;
	char	   *packed = NULL;
	Size		clen = 0;
	SiftMeasMask wire_bin_meas = SIFT_MM_ZERO;
	const bool	ext_dsets = opt != NULL && a->shape.ndsets > 0;
	const bool	ext_groups = opt != NULL && (a->shape.ndims > 0 || a->shape.nrollups > 0);
	const bool	ext_counts = cube_has_exact_counts(a);
	const bool	ext_top2 = ext_counts && cube_has_ext_top2(a, top2_min_rows);
	const uint8 ext_mode = (ext_counts ? SIFT_EXT_WIRE_COUNTS : 0U) |
		(ext_top2 ? (SIFT_EXT_WIRE_TOP2 | (top2_min_rows <= 2U ? SIFT_EXT_WIRE_TOP2_FULL : 0U)) : 0U);

	SIFT_INVARIANT(!a->partial, "scope cube: refusing to serialize partially loaded cube");
	if (a->shape.dim_bins && (a->shape.ndims > 0 || a->shape.nrollups > 0))
		for (uint32 m = 0; m < a->shape.nmeas; m++)
			if (sift_mm_test(a->shape.bin_meas, m) && (sift_scube_leaf_at(a, m, &(SiftScopeLeafAgg) {0})->zflags & SIFT_SLA_BINS))
				sift_mm_set(&wire_bin_meas, m);

	initStringInfo(&raw);
	h.flags = SIFT_SCUBE_FLOAT_BITS | (put_payload(&raw, a, wire_bin_meas, ext_groups, ext_mode, false) ? SIFT_SCUBE_NULL_LEAVES : 0);
	h.flags |= (a->shape.minmax ? SIFT_SCUBE_MINMAX : 0) |
		(a->shape.ndsets > 0 ? SIFT_SCUBE_HAS_DSETS | (ext_dsets ? SIFT_SCUBE_EXTERNAL_DSETS : SIFT_SCUBE_DSET_FRAME) : 0) |
		(a->shape.nrollups > 0 ? SIFT_SCUBE_HAS_ROLLUP : 0) |
		(ext_groups ? SIFT_SCUBE_EXTERNAL_GROUPS :
		 ((a->shape.ndims > 0 || a->shape.nrollups > 0) ? SIFT_SCUBE_SPARSE_DIM | SIFT_SCUBE_COLUMNS : 0)) |
		(!ext_groups && sift_mm_any(wire_bin_meas) ? SIFT_SCUBE_DIM_BINS : 0) |
		(ext_counts ? SIFT_SCUBE_EXTREMA_COUNTS : 0) |
		(ext_top2 ? SIFT_SCUBE_EXTREMA_TOP2 : 0);
	h.nleaf_aggs = a->shape.nmeas;
	h.ndims = a->shape.ndims;
	h.nrollups = a->shape.nrollups;
	h.raw_len = raw.len;
	h.row_count = a->row_count;
	if (sizeof(h) + raw.len >= SIFT_SCUBE_LZ4_MIN && sift_scope_inner_lz4())
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw.len);

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw.data, raw.len, packed, cap);
	}
	if (clen > 0 && clen < (Size) raw.len)
	{
		h.flags |= SIFT_SCUBE_LZ4;
		h.comp_len = (uint32) clen;
		body = packed;
	}
	else
	{
		h.comp_len = raw.len;
		clen = raw.len;
		body = raw.data;
	}
	if (!sift_test_scope_force_dense && opt != NULL && !(h.flags & SIFT_SCUBE_LZ4) &&
		h.nleaf_aggs <= UINT8_MAX && h.ndims <= 15 && h.nrollups <= 15)
	{
		StringInfoData craw,
					chdr;
		uint16		cflags = h.flags | SIFT_SCUBE_COMPACT;

		initStringInfo(&craw);
		if (put_payload(&craw, a, wire_bin_meas, ext_groups, ext_mode, true))
			cflags |= SIFT_SCUBE_NULL_LEAVES;
		else
			cflags &= ~SIFT_SCUBE_NULL_LEAVES;
		initStringInfo(&chdr);
		appendBinaryStringInfo(&chdr, (char *) &cflags, sizeof(cflags));
		wire_put_u8(&chdr, (uint8) h.nleaf_aggs);
		wire_put_u8(&chdr, (uint8) ((h.ndims << 4) | h.nrollups));
		wire_put_var(&chdr, h.row_count);
		if (cflags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
			wire_put_var(&chdr, (uint64) craw.len);
		if ((Size) chdr.len + (Size) craw.len < sizeof(h) + clen)
		{
			appendBinaryStringInfo(out, chdr.data, chdr.len);
			appendBinaryStringInfo(out, craw.data, craw.len);
			pfree(chdr.data);
			pfree(craw.data);
			goto write_tail;
		}
		pfree(chdr.data);
		pfree(craw.data);
	}
	appendBinaryStringInfo(out, (char *) &h, sizeof(h));
	appendBinaryStringInfo(out, body, clen);
write_tail:
	if (ext_dsets || ext_groups)
	{
		const uint8 dmask = ext_dsets ? sift_opt_dset_present_mask(a) : 0;
		const uint16 gmask = ext_groups ? sift_opt_group_present_mask(a) : 0;

		wire_put_u8(out, dmask);
		appendBinaryStringInfo(out, (char *) &gmask, sizeof(gmask));
		if (ext_dsets && dmask != 0)
		{
			StringInfoData f;

			initStringInfo(&f);
			sift_opt_put_dset_frame(&f, a, dmask);
			wire_put_var(out, sift_opt_stream_append(&opt->dset, f.data, (uint32) f.len));
			pfree(f.data);
		}
		if (ext_groups && gmask != 0)
		{
			StringInfoData f;

			initStringInfo(&f);
			sift_opt_put_group_frame(&f, a, gmask, wire_bin_meas, ext_mode);
			wire_put_var(out, sift_opt_stream_append(&opt->group, f.data, (uint32) f.len));
			pfree(f.data);
		}
	}
	else if (a->shape.ndsets > 0)
		put_dsets(out, a);
	if (packed != NULL)
		pfree(packed);
	pfree(raw.data);
}

void
sift_scube_write_opt(StringInfo out, const SiftScopeCubeAcc *a, SiftOptWriters *opt)
{
	sift_scube_write_ex(out, a, opt, SIFT_EXT_TOP2_MIN_ROWS);
}

void
sift_scube_write(StringInfo out, const SiftScopeCubeAcc *a)
{
	sift_scube_write_ex(out, a, NULL, 2U);
}

static void
get_columns(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, bool wire_dim_bins, uint8 ext_mode)
{
	const uint32 nk = d->nk;

	sift_phase_visit(sift_resource_id(scope_cube_pack, get_columns_visits, count));
	for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
	{
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			char	   *rec = sift_dim_rec(&a->shape, d, g);
			uint64		count = *sift_rec_cnt(rec, nk);
			uint64		nn = wire_get_var(c);

			if (nn > count)
				c->bad = true;
			sift_rec_m(rec, nk)[m].nn = nn;
		}
		sift_opt_get_dim_meas_tail(c, a, d, m, wire_dim_bins, false, ext_mode);
	}
}

static void
get_dim(WireCur *c, SiftScopeCubeAcc *a, uint32 i, uint16 flags, bool wire_dim_bins)
{
	SiftScopeDim *d = sift_opt_get_dim_head(c, a, i);
	uint32		nk,
				ng;

	if (d == NULL)
		return;
	nk = d->nk;
	ng = d->ngroups;
	if (flags & SIFT_SCUBE_COLUMNS)
	{
		get_columns(c, a, d, wire_dim_bins, sift_ext_wire_mode(flags));
		return;
	}
	for (uint32 g = 0; g < ng; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		SiftScopeGroupM *gm = sift_rec_m(rec, nk);
		SiftScopeGroupExt *ext = a->shape.minmax ? sift_rec_ext(&a->shape, rec, nk) : NULL;
		SiftScopeGroupBins *bins = a->shape.dim_bins ? sift_rec_bins(&a->shape, rec, nk) : NULL;

		if (flags & SIFT_SCUBE_SPARSE_DIM)
		{
			uint64		nn_mask = wire_get_var(c);

			if (c->bad || nn_mask >= (UINT64CONST(1) << a->shape.nmeas))
			{
				c->bad = true;
				return;
			}
			for (uint32 m = 0; m < a->shape.nmeas; m++)
			{
				if (!(nn_mask & (UINT64CONST(1) << m)))
					continue;
				gm[m].nn = wire_get_var(c);
				if (gm[m].nn == 0)
				{
					c->bad = true;
					return;
				}
				if (is_float(a, m))
					wire_get_bytes(c, &gm[m].sum_f, sizeof(double));
				else
					gm[m].sum = wire_unzig128(wire_get_var128(c));
				if (ext != NULL)
				{
					ext[m].min = wire_unzig(wire_get_var(c));
					ext[m].max = wire_unzig(wire_get_var(c));
				}
				if (wire_dim_bins && sift_mm_test(a->shape.bin_meas, m))
				{
					SiftScopeGroupBins *gb = bins != NULL ? &bins[sift_shape_bin_ord(&a->shape, (int) m)] : NULL;

					for (int b = 0; b < 5; b++)
					{
						uint64		bv = wire_get_var(c);

						if (c->bad || bv > gm[m].nn)
						{
							c->bad = true;
							return;
						}
						if (gb != NULL)
							gb->bin_n[b] = bv;
					}
				}
			}
		}
		else
		{
			for (uint32 m = 0; m < a->shape.nmeas; m++)
			{
				SiftCI128	s128;

				gm[m].nn = wire_get_var(c);
				s128 = wire_unzig128(wire_get_var128(c));
				if (is_float(a, m))
					wire_get_bytes(c, &gm[m].sum_f, sizeof(double));
				else
					gm[m].sum = s128;
				if (ext != NULL)
				{
					ext[m].min = wire_unzig(wire_get_var(c));
					ext[m].max = wire_unzig(wire_get_var(c));
				}
			}
		}
		if (c->bad)
			return;
	}
}

static void
get_dsets(WireCur *c, SiftScopeCubeAcc *a, bool signed64)
{
	for (uint32 d = 0; d < a->shape.ndsets; d++)
		if (!sift_opt_get_one_dset(c, a, d, signed64))
		{
			c->bad = true;
			return;
		}
}

static bool
get_payload(const char *p, uint32 len, const SiftScopeCubeHeader *h, SiftScopeCubeAcc *a,
			const SiftScopeMeta *m, uint8 want_dsets, bool want_dim_bins)
{
	WireCur		c;
	SiftScopeShape s = {0};
	int64		tb[2];
	SiftMeasMask nulls;
	const bool	wire_dim_bins = (h->flags & SIFT_SCUBE_DIM_BINS) != 0;
	const bool	float_bits = (h->flags & SIFT_SCUBE_FLOAT_BITS) != 0;
	const bool	ext_groups = (h->flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0;
	const bool	ext_dsets = (h->flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0;
	const bool	inline_dsets = (h->flags & SIFT_SCUBE_HAS_DSETS) && !ext_dsets && !(h->flags & SIFT_SCUBE_DSET_FRAME);

	wire_cur(&c, p, len);
	s.nmeas = h->nleaf_aggs;
	s.ndims = h->ndims;
	s.nrollups = h->nrollups;
	s.minmax = (h->flags & SIFT_SCUBE_MINMAX) != 0;
	memset(a, 0, sizeof(*a));
	a->shape = s;
	a->leaf = palloc0(sizeof(SiftScopeLeafAgg) * s.nmeas);
	a->row_count = h->row_count;
	if (h->flags & SIFT_SCUBE_COMPACT)
		get_time_compact(&c, &a->has_time, &a->time_min, &a->time_max);
	else
	{
		a->has_time = wire_get_u8(&c);
		wire_get_bytes(&c, tb, sizeof(tb));
		a->time_min = tb[0];
		a->time_max = tb[1];
	}
	if (h->flags & SIFT_SCUBE_EXTREMA_COUNTS)
		get_time_counts(&c, a);
	for (uint32 d = 0; d < s.ndims; d++)
		a->dim[d].nk = 1;
	if (ext_groups && m != NULL && m->nrollups_meta == s.nrollups)
		for (uint32 r = 0; r < s.nrollups; r++)
		{
			a->shape.rollup[r] = m->rollup_def[r];
			a->rollup[r].nk = m->rollup_def[r].nd;
		}
	nulls = get_null_leaves(&c, h, &a->shape);
	for (uint32 mi = 0; mi < s.nmeas && !c.bad; mi++)
		get_leaf(&c, &a->leaf[mi], &a->shape, mi, nulls, h->row_count, float_bits);
	if (!c.bad && (h->flags & SIFT_SCUBE_EXTREMA_COUNTS))
		get_leaf_ext_counts(&c, a);
	if (!c.bad && (h->flags & SIFT_SCUBE_EXTREMA_TOP2))
		get_leaf_ext_top2(&c, a);
	if (wire_dim_bins && !sift_mm_any(a->shape.bin_meas))
		c.bad = true;
	a->shape.dim_bins = wire_dim_bins && want_dim_bins && sift_mm_any(a->shape.bin_meas);
	if (!ext_groups)
		for (uint32 i = 0; i < s.ndims + s.nrollups && !c.bad; i++)
		{
			if (float_bits && (h->flags & SIFT_SCUBE_COLUMNS))
				sift_opt_get_dim_sparse(&c, a, i, wire_dim_bins, true, sift_ext_wire_mode(h->flags));
			else
				get_dim(&c, a, i, h->flags, wire_dim_bins);
		}
	if (!c.bad && (h->flags & SIFT_SCUBE_HAS_DSETS))
	{
		a->shape.ndsets = wire_get_u8(&c);
		if (a->shape.ndsets == 0 || a->shape.ndsets > SIFT_SCOPE_DSETS_CAP)
			c.bad = true;
		else if (inline_dsets)
		{
			if (want_dsets != 0)
				get_dsets(&c, a, float_bits);
			else
				a->partial = true;
		}
	}
	if (c.bad || ((!inline_dsets || want_dsets != 0) && c.p != c.end))
	{
		sift_scube_free(a);
		return false;
	}
	return true;
}

bool
sift_scube_read_header(const SiftScopeSection *s, uint64 off, uint32 len, SiftScopeCubeHeader *h, uint32 *hdr_len)
{
	uint16		flags;

	if (len < sizeof(flags) || !sift_scope_bytes_fit(s, off, len))
		return false;
	sift_scope_bytes_read(s, off, sizeof(flags), &flags);
	if (flags & SIFT_SCUBE_COMPACT)
	{
		uint8		hbuf[32];
		uint32		take = Min(len, (uint32) sizeof(hbuf));
		WireCur		c;
		uint8		dr;
		uint64		rc,
					cl;
		uint32		hlen;

		if ((flags & ~SIFT_SCUBE_KNOWN) || (flags & SIFT_SCUBE_LZ4))
			return false;
		sift_scope_bytes_read(s, off, take, hbuf);
		wire_cur(&c, (const char *) hbuf + sizeof(flags), take - sizeof(flags));
		memset(h, 0, sizeof(*h));
		h->flags = flags;
		h->nleaf_aggs = wire_get_u8(&c);
		dr = wire_get_u8(&c);
		h->ndims = dr >> 4;
		h->nrollups = dr & 0x0F;
		rc = wire_get_var(&c);
		if (flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
			cl = wire_get_var(&c);
		else
			cl = 0;
		if (c.bad)
			return false;
		hlen = (uint32) (c.p - (const char *) hbuf);
		if (hlen > len)
			return false;
		h->row_count = rc;
		if (!(flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)))
			cl = len - hlen;
		if (cl > UINT32_MAX)
			return false;
		h->comp_len = (uint32) cl;
		h->raw_len = (uint32) cl;
		*hdr_len = hlen;
	}
	else
	{
		if (len < sizeof(*h))
			return false;
		sift_scope_bytes_read(s, off, sizeof(*h), h);
		*hdr_len = sizeof(*h);
	}
	if ((h->flags & ~SIFT_SCUBE_KNOWN) || h->nleaf_aggs > SIFT_SCOPE_MEAS_CAP ||
		h->ndims > SIFT_SCOPE_DIMS_CAP || h->nrollups > SIFT_SCOPE_ROLLUPS_CAP ||
		!!(h->flags & SIFT_SCUBE_HAS_ROLLUP) != (h->nrollups > 0))
		return false;
	if ((h->flags & SIFT_SCUBE_DSET_FRAME) && (h->flags & SIFT_SCUBE_EXTERNAL_DSETS))
		return false;
	if ((h->flags & SIFT_SCUBE_EXTERNAL_DSETS) && !(h->flags & SIFT_SCUBE_HAS_DSETS))
		return false;
	if ((h->flags & SIFT_SCUBE_EXTERNAL_GROUPS) && (h->ndims == 0 && h->nrollups == 0))
		return false;
	if ((h->flags & (SIFT_SCUBE_DIM_BINS | SIFT_SCUBE_COLUMNS)) &&
		(!(h->flags & SIFT_SCUBE_SPARSE_DIM) || (h->ndims == 0 && h->nrollups == 0)))
		return false;
	if (h->flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
		return h->comp_len < len - *hdr_len;
	return h->comp_len == len - *hdr_len;
}

static bool
read_ext_kind(const SiftScopeMeta *m, uint32 magic, uint32 ord, bool is_dset,
			  SiftScopeCubeAcc *a, uint16 pmask, uint16 wmask, bool dim_bins, uint8 ext_mode)
{
	if ((pmask & wmask) == 0)
	{
		a->partial = true;
		return true;
	}
	{
		char	   *fbuf = NULL;
		uint32		flen = 0;
		bool		ok;

		if (m == NULL ||
			!sift_opt_stream_read_frame(m, magic, ord, is_dset, true, &fbuf, &flen))
			return false;
		ok = is_dset
			? sift_opt_get_dset_frame(fbuf, flen, a, (uint8) pmask, (uint8) wmask)
			: sift_opt_get_group_frame(fbuf, flen, a, pmask, wmask, dim_bins, ext_mode);
		pfree(fbuf);
		if (!ok)
			return false;
		if ((pmask & ~wmask) != 0)
			a->partial = true;
		return true;
	}
}

static bool
load_ext_streams(const SiftScopeMeta *m, const SiftScopeCubeHeader *h, const char *tail, uint32 tail_len,
				 SiftScopeNeedMask need, SiftScopeCubeAcc *a)
{
	WireCur		c;
	uint8		dmask = 0;
	uint16		gmask = 0;
	uint64		dord = 0,
				gord = 0;
	const uint8 want_d = sift_need_dset_mask(need);
	const uint16 want_g = sift_need_group_mask(need, a->shape.ndims, a->shape.nrollups);

	wire_cur(&c, tail, tail_len);
	dmask = wire_get_u8(&c);
	wire_get_bytes(&c, &gmask, sizeof(gmask));
	if ((h->flags & SIFT_SCUBE_EXTERNAL_DSETS) && dmask != 0)
		dord = wire_get_var(&c);
	if ((h->flags & SIFT_SCUBE_EXTERNAL_GROUPS) && gmask != 0)
		gord = wire_get_var(&c);
	if (c.bad || c.p != c.end)
		return false;
	if ((h->flags & SIFT_SCUBE_EXTERNAL_DSETS) && dmask != 0 &&
		!read_ext_kind(m, SIFT_OPT_STREAM_MAGIC_DSET,
					   (uint32) dord, true, a, dmask, want_d, false, 0))
		return false;
	if ((h->flags & SIFT_SCUBE_EXTERNAL_GROUPS) && gmask != 0 &&
		!read_ext_kind(m, SIFT_OPT_STREAM_MAGIC_GROUP,
					   (uint32) gord, false, a, gmask, want_g, need.dim_bins, sift_ext_wire_mode(h->flags)))
		return false;
	return true;
}

bool
sift_scube_read_ext(const SiftScopeMeta *m, const SiftScopeSection *s, uint64 off, uint32 len,
					SiftScopeNeedMask need, SiftScopeCubeAcc *a)
{
	SiftScopeCubeHeader h;
	uint32		hlen;
	const char *p;
	char	   *owned;
	bool		ok;
	const uint8 want_d = sift_need_dset_mask(need);
	bool		read_tail;

	if (!sift_scube_read_header(s, off, len, &h, &hlen))
		return false;
	len -= hlen;
	read_tail = (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 ||
		(want_d != 0 && (h.flags & SIFT_SCUBE_DSET_FRAME) != 0);
	p = sift_scope_bytes_view(s, off + hlen, read_tail ? len : h.comp_len, &owned);
	if (!(h.flags & SIFT_SCUBE_LZ4))
		ok = h.comp_len == h.raw_len && get_payload(p, h.raw_len, &h, a, m, want_d, need.dim_bins);
	/* LZ4 cannot expand more than 255 to 1: a longer claim is a damaged header, and the buffer below is never larger than the bytes can fill */
	else if (h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len)
		ok = false;
	else
	{
		char	   *raw;

		sift_colz_require(SIFT_CC_ALG_LZ4, "cube stream");
		raw = palloc(h.raw_len);
		ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, p, h.comp_len, raw, h.raw_len) &&
			get_payload(raw, h.raw_len, &h, a, m, want_d, need.dim_bins);
		pfree(raw);
	}
	if (ok && (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)))
	{
		ok = load_ext_streams(m, &h, p + h.comp_len, len - h.comp_len, need, a);
		if (!ok)
			sift_scube_free(a);
	}
	else if (ok && (h.flags & SIFT_SCUBE_DSET_FRAME))
	{
		if (want_d != 0)
		{
			WireCur		c;

			wire_cur(&c, p + h.comp_len, len - h.comp_len);
			get_dsets(&c, a, (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0);
			ok = !c.bad && c.p == c.end;
			if (!ok)
				sift_scube_free(a);
		}
		else
			a->partial = true;
	}
	if (owned != NULL)
		pfree(owned);
	return ok;
}

bool
sift_scube_read_needs(const SiftScopeSection *s, uint64 off, uint32 len, bool distinct, bool dim_bins, SiftScopeCubeAcc *a)
{
	const SiftScopeNeedMask need = {
		.meas_mask = SIFT_MM_ALL,
		.dim_mask = UINT32_MAX,
		.map_mask = SIFT_MM_ALL,
		.rollup_mask = UINT16_MAX,
		.dset_mask = distinct ? UINT8_MAX : 0,
		.distinct = distinct,
		.dim_bins = dim_bins
	};

	return sift_scube_read_ext(NULL, s, off, len, need, a);
}

bool
sift_scube_read_bytes(const char *p, uint32 len, SiftScopeCubeAcc *a, bool distinct, bool dim_bins)
{
	const SiftScopeSection s = {.p = p,.len = len};

	return sift_scube_read_needs(&s, 0, len, distinct, dim_bins, a);
}

bool sift_scube_read(const char *p, uint32 len, SiftScopeCubeAcc *a) { return sift_scube_read_bytes(p, len, a, true, true); }

static bool
get_leaf_nn(const char *p, uint32 len, const SiftScopeCubeHeader *h, SiftMeasMask meas_mask,
			uint64 *nnull_out, uint16 *zflags_out)
{
	WireCur		c;
	SiftScopeShape shape = {0};
	int64		tb[2];
	SiftMeasMask nulls, rem = meas_mask;

	wire_cur(&c, p, len);
	{
		SiftScopeCubeAcc tmp = {.row_count = h->row_count};

		if (h->flags & SIFT_SCUBE_COMPACT)
			get_time_compact(&c, &tmp.has_time, &tmp.time_min, &tmp.time_max);
		else
		{
			tmp.has_time = wire_get_u8(&c) != 0;
			wire_get_bytes(&c, tb, sizeof(tb));
			tmp.time_min = tb[0];
			tmp.time_max = tb[1];
		}
		if (h->flags & SIFT_SCUBE_EXTREMA_COUNTS)
			get_time_counts(&c, &tmp);
	}
	nulls = get_null_leaves(&c, h, &shape);
	for (uint32 m = 0; m < h->nleaf_aggs && !c.bad; m++)
	{
		SiftScopeLeafAgg l;

		get_leaf(&c, &l, &shape, m, nulls, h->row_count, (h->flags & SIFT_SCUBE_FLOAT_BITS) != 0);
		zflags_out[m] = l.zflags;
		nnull_out[m] = l.nnull;
		if (sift_mm_any(meas_mask))
		{
			sift_mm_clear(&rem, m);
			if (!sift_mm_any(rem))
				break;
		}
	}
	return !c.bad;
}

bool
sift_scube_read_leaf_nn(const char *p, uint32 len, SiftMeasMask meas_mask,
						uint64 *row_count_out, uint64 *nnull_out,
						uint16 *zflags_out, uint16 *nmeas_out)
{
	SiftScopeCubeHeader h;
	uint32		hlen;
	char		sbuf[4096];
	char	   *raw;
	bool		ok;

	if (!sift_scube_read_header(&(SiftScopeSection) {.p = p,.len = len}, 0, len, &h, &hlen))
		return false;
	*row_count_out = h.row_count;
	*nmeas_out = h.nleaf_aggs;
	if (!(h.flags & SIFT_SCUBE_LZ4))
		return h.comp_len == h.raw_len && get_leaf_nn(p + hlen, h.raw_len, &h, meas_mask, nnull_out, zflags_out);
	if (h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len)
		return false;
	sift_colz_require(SIFT_CC_ALG_LZ4, "cube stream");
	raw = h.raw_len <= sizeof(sbuf) ? sbuf : palloc(h.raw_len);
	ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, p + hlen, h.comp_len, raw, h.raw_len) &&
		get_leaf_nn(raw, h.raw_len, &h, meas_mask, nnull_out, zflags_out);
	if (raw != sbuf)
		pfree(raw);
	return ok;
}

/* The raw state of a cube, for a run of a build to read back in the same backend: the fields and the tables as they are in memory */
void
sift_scube_dump(StringInfo out, const SiftScopeCubeAcc *a)
{
	const uint32 ndim = a->shape.ndims + a->shape.nrollups;

	SIFT_INVARIANT(!a->partial, "scope cube: refusing to dump partially loaded cube");
	sift_scube_sort(a);
	appendBinaryStringInfo(out, &a->shape, sizeof(a->shape));
	appendBinaryStringInfo(out, &a->row_count, sizeof(a->row_count));
	appendBinaryStringInfo(out, &a->time_min, sizeof(a->time_min));
	appendBinaryStringInfo(out, &a->time_max, sizeof(a->time_max));
	appendBinaryStringInfo(out, &a->time_nn, sizeof(a->time_nn));
	appendBinaryStringInfo(out, &a->time_min_cnt, sizeof(a->time_min_cnt));
	appendBinaryStringInfo(out, &a->time_max_cnt, sizeof(a->time_max_cnt));
	appendBinaryStringInfo(out, &a->has_time, sizeof(a->has_time));
	appendBinaryStringInfo(out, &a->null_leaves, sizeof(a->null_leaves));
	if (a->leaf != NULL)
		appendBinaryStringInfo(out, a->leaf, sizeof(*a->leaf) * (a->shape.nmeas - sift_mm_popcount(a->null_leaves)));
	for (uint32 i = 0; i < ndim; i++)
	{
		const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];

		appendBinaryStringInfo(out, &d->ngroups, sizeof(d->ngroups));
		appendBinaryStringInfo(out, &d->overflow, sizeof(d->overflow));
		appendBinaryStringInfo(out, d->groups, (Size) d->ngroups * sift_rec_size(&a->shape, d->nk));
	}
	for (uint32 s = 0; s < a->shape.ndsets; s++)
	{
		const bool	overflow = a->dset[s] != NULL && a->dset[s]->overflow;
		uint32		n;
		const int64 *ids = overflow ? NULL : sift_scube_dset_ids(a, s, &n);

		n = overflow ? UINT32_MAX : ids == NULL ? 0 : n;
		appendBinaryStringInfo(out, &n, sizeof(n));
		if (!overflow && n > 0)
			appendBinaryStringInfo(out, ids, sizeof(int64) * n);
	}
}

static const char *
raw_take(WireCur *c, void *dst, Size n)
{
	const char *p = c->p;

	if ((Size) (c->end - c->p) < n)
		return NULL;
	if (dst != NULL)
		memcpy(dst, p, n);
	c->p += n;
	return p;
}

/* Reads what sift_scube_dump wrote into a, which owns its tables; false when the bytes do not hold a cube */
static void
undump_dset_aligned(SiftScopeCubeAcc *a, uint32 s, const char *ids, uint32 n)
{
	int64		buf[64];
	uint32		off = 0;

	while (off < n)
	{
		const uint32 take = Min(n - off, (uint32) lengthof(buf));

		memcpy(buf, ids + (Size) off * sizeof(int64), (Size) take * sizeof(int64));
		sift_scube_dset_append(a, s, buf, take);
		off += take;
	}
}

bool
sift_scube_undump(const char *p, uint32 len, SiftScopeCubeAcc *a)
{
	WireCur		c = {p, p + len, false};
	SiftScopeShape shape;
	uint32		ndim;
	bool		ok;

	if (!raw_take(&c, &shape, sizeof(shape)))
		return false;
	sift_scube_init_group(a, shape);
	ndim = shape.ndims + shape.nrollups;
	ok = raw_take(&c, &a->row_count, sizeof(a->row_count)) && raw_take(&c, &a->time_min, sizeof(a->time_min)) &&
		raw_take(&c, &a->time_max, sizeof(a->time_max)) && raw_take(&c, &a->time_nn, sizeof(a->time_nn)) &&
		raw_take(&c, &a->time_min_cnt, sizeof(a->time_min_cnt)) && raw_take(&c, &a->time_max_cnt, sizeof(a->time_max_cnt)) &&
		raw_take(&c, &a->has_time, sizeof(a->has_time)) &&
		raw_take(&c, &a->null_leaves, sizeof(a->null_leaves)) &&
		!sift_mm_any(sift_mm_andnot(a->null_leaves, sift_mm_low_bits(shape.nmeas)));
	if (ok)
	{
		const Size bytes = sizeof(*a->leaf) * (shape.nmeas - sift_mm_popcount(a->null_leaves));

		a->leaf = palloc(bytes);
		ok = raw_take(&c, a->leaf, bytes) != NULL;
	}
	for (uint32 i = 0; ok && i < ndim; i++)
	{
		SiftScopeDim *d = i < shape.ndims ? &a->dim[i] : &a->rollup[i - shape.ndims];
		uint32		ng;
		const char *g;

		ok = raw_take(&c, &ng, sizeof(ng)) && raw_take(&c, &d->overflow, sizeof(d->overflow)) &&
			(g = raw_take(&c, NULL, (Size) ng * sift_rec_size(&shape, d->nk))) != NULL;
		if (ok && ng > 0)
		{
			sift_dim_size(a, d, ng);
			memcpy(d->groups, g, (Size) ng * sift_rec_size(&shape, d->nk));
		}
	}
	for (uint32 s = 0; ok && s < shape.ndsets; s++)
	{
		uint32		n;
		const char *ids;

		ok = raw_take(&c, &n, sizeof(n));
		if (ok && n == UINT32_MAX)
			sift_scube_dset_append(a, s, NULL, 1);
		else if (ok && n > 0 && (ok = (ids = raw_take(&c, NULL, sizeof(int64) * (Size) n)) != NULL))
			undump_dset_aligned(a, s, ids, n);
	}
	return ok && c.p == c.end;
}
