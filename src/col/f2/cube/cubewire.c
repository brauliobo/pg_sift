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
#include "col/f2/cube/wire.h"

static inline bool
is_float(const SiftScopeCubeAcc *a, uint32 m)
{
	return (a->shape.float_meas >> m) & 1;
}

static void
put_dim(StringInfo out, const SiftScopeCubeAcc *a, uint32 i, uint32 wire_bin_meas)
{
	const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];
	uint32		nk = d->nk;

	sift_phase_visit(sift_resource_id(scope_cube_pack, put_dim_visits, count));
	sift_sdim_sort(&a->shape, (SiftScopeDim *) d);
	if (i >= a->shape.ndims)
	{
		const SiftScopeRollupDef *def = &a->shape.rollup[i - a->shape.ndims];

		wire_put_u8(out, def->nd);
		appendBinaryStringInfo(out, (char *) def->dim, def->nd);
	}
	wire_put_var(out, d->ngroups);
	wire_put_u8(out, d->overflow);
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		const int64 *k = sift_rec_key(sift_dim_rec(&a->shape, d, g));
		const int64 *p = g == 0 ? NULL : sift_rec_key(sift_dim_rec(&a->shape, d, g - 1));

		for (uint32 j = 0; j < nk; j++)
			wire_put_var(out, nk == 1 ? (p == NULL ? wire_zig(k[j]) : (uint64) k[j] - (uint64) p[j]) : wire_zig((int64) ((uint64) k[j] - (p == NULL ? 0 : (uint64) p[j]))));
	}
	for (uint32 g = 0; g < d->ngroups; g++)
		wire_put_var(out, *sift_rec_cnt(sift_dim_rec(&a->shape, d, g), nk));
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		for (uint32 g = 0; g < d->ngroups; g++)
			wire_put_var(out, sift_rec_m(sift_dim_rec(&a->shape, d, g), nk)[m].nn);
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			const SiftScopeGroupM *gm = sift_rec_m(sift_dim_rec(&a->shape, d, g), nk) + m;

			if (gm->nn == 0)
				continue;
			if (is_float(a, m))
				appendBinaryStringInfo(out, (char *) &gm->sum_f, sizeof(double));
			else
				wire_put_var128(out, wire_zig128(gm->sum));
		}
		if (a->shape.minmax)
			for (uint32 g = 0; g < d->ngroups; g++)
			{
				char	   *rec = sift_dim_rec(&a->shape, d, g);
				const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, nk) + m;

				if (!sift_rec_m(rec, nk)[m].nn)
					continue;
				wire_put_var(out, wire_zig(ext->min));
				wire_put_var(out, wire_zig(ext->max));
			}
		if ((wire_bin_meas >> m) & 1)
		{
			uint32		ord = sift_shape_bin_ord(&a->shape, m);

			for (int b = 0; b < 5; b++)
				for (uint32 g = 0; g < d->ngroups; g++)
				{
					char	   *rec = sift_dim_rec(&a->shape, d, g);

					if (sift_rec_m(rec, nk)[m].nn)
						wire_put_var(out, sift_rec_bins(&a->shape, rec, nk)[ord].bin_n[b]);
				}
		}
	}
}

static void
put_dsets(StringInfo out, const SiftScopeCubeAcc *a)
{
	for (uint32 d = 0; d < a->shape.ndsets; d++)
	{
		uint32		n;
		const uint32 *ids;

		if (a->dset[d] != NULL && a->dset[d]->overflow)
		{
			wire_put_var(out, UINT64_MAX);
			continue;
		}
		ids = sift_scube_dset_ids(a, d, &n);
		wire_put_var(out, n);
		for (uint32 i = 0; i < n; i++)
			wire_put_var(out, i == 0 ? ids[0] : ids[i] - ids[i - 1]);
	}
}

static uint32
put_null_leaves(StringInfo out, const SiftScopeCubeAcc *a)
{
	uint32		nulls = 0, floats = 0, bins = 0;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);
		const uint32 bit = UINT32_C(1) << m;

		if (l->nnull != a->row_count || (l->zflags & ~(SIFT_SLA_FLOAT | SIFT_SLA_BINS)))
			continue;
		nulls |= bit;
		if (l->zflags & SIFT_SLA_FLOAT)
			floats |= bit;
		if (l->zflags & SIFT_SLA_BINS)
			bins |= bit;
	}
	if (nulls == 0 || sift_varint_len(nulls) + sift_varint_len(floats) + sift_varint_len(bins) >=
		5 * sift_pc64(nulls) + sizeof(double) * sift_pc64(floats) + 5 * sift_pc64(bins))
		return 0;
	wire_put_var(out, nulls);
	wire_put_var(out, floats);
	wire_put_var(out, bins);
	return nulls;
}

static uint32
get_null_leaves(WireCur *c, const SiftScopeCubeHeader *h, SiftScopeShape *s)
{
	uint64		nulls, floats, bins;

	if (!(h->flags & SIFT_SCUBE_NULL_LEAVES))
		return 0;
	nulls = wire_get_var(c);
	floats = wire_get_var(c);
	bins = wire_get_var(c);
	if (nulls == 0 || (nulls >> h->nleaf_aggs) != 0 || ((floats | bins) & ~nulls) != 0)
		c->bad = true;
	s->float_meas = (uint32) floats;
	s->bin_meas = (uint32) bins;
	return (uint32) nulls;
}

static void
get_leaf(WireCur *c, SiftScopeLeafAgg *l, SiftScopeShape *s, uint32 m, uint32 nulls, uint64 rows)
{
	const uint32 bit = UINT32_C(1) << m;

	if (nulls & bit)
	{
		l->zflags = sift_scube_leaf_flags(s, m);
		l->nnull = rows;
		return;
	}
	l->zflags = wire_get_u8(c);
	l->nnull = wire_get_var(c);
	l->min = wire_unzig(wire_get_var(c));
	l->max = wire_unzig(wire_get_var(c));
	l->sum = wire_unzig128(wire_get_var128(c));
	if (l->zflags & SIFT_SLA_FLOAT)
	{
		wire_get_bytes(c, &l->sum_f, sizeof(double));
		s->float_meas |= bit;
	}
	if (l->zflags & SIFT_SLA_BINS)
	{
		s->bin_meas |= bit;
		for (int b = 0; b < 5; b++)
			l->bin_n[b] = wire_get_var(c);
	}
}

static uint32
put_payload(StringInfo out, const SiftScopeCubeAcc *a, uint32 wire_bin_meas)
{
	SiftScopeShape s = a->shape;
	int64		tb[2] = {a->time_min, a->time_max};
	uint32		nulls;

	wire_put_u8(out, a->has_time);
	appendBinaryStringInfo(out, (char *) tb, sizeof(tb));
	nulls = put_null_leaves(out, a);
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		SiftScopeLeafAgg empty;
		const SiftScopeLeafAgg *l = sift_scube_leaf_at(a, m, &empty);

		if ((nulls >> m) & 1)
			continue;
		wire_put_u8(out, (uint8) l->zflags);
		wire_put_var(out, l->nnull);
		/* STOR[STOR-SCOPE-08]: cube leaf min/max/sum zigzag varints (float 9-10 B; raw 8 B deferred) */
		wire_put_var(out, wire_zig(l->min));
		wire_put_var(out, wire_zig(l->max));
		wire_put_var128(out, wire_zig128(l->sum));
		if (l->zflags & SIFT_SLA_FLOAT)
			appendBinaryStringInfo(out, (char *) &l->sum_f, sizeof(double));
		if (l->zflags & SIFT_SLA_BINS)
			for (int b = 0; b < 5; b++)
				wire_put_var(out, l->bin_n[b]);
	}
	for (uint32 i = 0; i < s.ndims + s.nrollups; i++)
		put_dim(out, a, i, wire_bin_meas);
	if (s.ndsets > 0)
		wire_put_u8(out, s.ndsets);
	return nulls;
}

void
sift_scube_write(StringInfo out, const SiftScopeCubeAcc *a)
{
	SiftScopeCubeHeader h = {0};
	StringInfoData raw;
	const char *body;
	char	   *packed = NULL;
	Size		clen = 0;
	uint32		wire_bin_meas = 0;

	if (a->shape.dim_bins && (a->shape.ndims > 0 || a->shape.nrollups > 0))
		for (uint32 m = 0; m < a->shape.nmeas; m++)
			if (((a->shape.bin_meas >> m) & 1) && (sift_scube_leaf_at(a, m, &(SiftScopeLeafAgg) {0})->zflags & SIFT_SLA_BINS))
				wire_bin_meas |= UINT32_C(1) << m;

	initStringInfo(&raw);
	h.flags = put_payload(&raw, a, wire_bin_meas) ? SIFT_SCUBE_NULL_LEAVES : 0;
	h.flags |= (a->shape.minmax ? SIFT_SCUBE_MINMAX : 0) |
		(a->shape.ndsets > 0 ? SIFT_SCUBE_HAS_DSETS | SIFT_SCUBE_DSET_FRAME : 0) |
		(a->shape.nrollups > 0 ? SIFT_SCUBE_HAS_ROLLUP : 0) |
		((a->shape.ndims > 0 || a->shape.nrollups > 0) ? SIFT_SCUBE_SPARSE_DIM | SIFT_SCUBE_COLUMNS : 0) |
		(wire_bin_meas != 0 ? SIFT_SCUBE_DIM_BINS : 0);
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
	appendBinaryStringInfo(out, (char *) &h, sizeof(h));
	appendBinaryStringInfo(out, body, clen);
	if (a->shape.ndsets > 0)
		put_dsets(out, a);
	if (packed != NULL)
		pfree(packed);
	pfree(raw.data);
}

static void
get_columns(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, bool wire_dim_bins)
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
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			SiftScopeGroupM *gm = sift_rec_m(sift_dim_rec(&a->shape, d, g), nk) + m;

			if (gm->nn == 0)
				continue;
			if (is_float(a, m))
				wire_get_bytes(c, &gm->sum_f, sizeof(double));
			else
				gm->sum = wire_unzig128(wire_get_var128(c));
		}
		if (a->shape.minmax)
			for (uint32 g = 0; g < d->ngroups; g++)
			{
				char	   *rec = sift_dim_rec(&a->shape, d, g);
				SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, nk) + m;

				if (!sift_rec_m(rec, nk)[m].nn)
					continue;
				ext->min = wire_unzig(wire_get_var(c));
				ext->max = wire_unzig(wire_get_var(c));
			}
		if (wire_dim_bins && ((a->shape.bin_meas >> m) & 1))
		{
			uint32		ord = sift_shape_bin_ord(&a->shape, m);

			for (int b = 0; b < 5; b++)
				for (uint32 g = 0; g < d->ngroups; g++)
				{
					char	   *rec = sift_dim_rec(&a->shape, d, g);
					uint64		nn = sift_rec_m(rec, nk)[m].nn;
					uint64		v;

					if (nn == 0)
						continue;
					v = wire_get_var(c);
					if (v > nn)
						c->bad = true;
					if (a->shape.dim_bins)
						sift_rec_bins(&a->shape, rec, nk)[ord].bin_n[b] = v;
				}
		}
	}
}

static void
get_dim(WireCur *c, SiftScopeCubeAcc *a, uint32 i, uint16 flags, bool wire_dim_bins)
{
	SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];
	uint64		ng;
	uint32		nk;

	if (i >= a->shape.ndims)
	{
		SiftScopeRollupDef *def = &a->shape.rollup[i - a->shape.ndims];

		def->nd = wire_get_u8(c);
		if (def->nd < 1 || def->nd > SIFT_SCOPE_RDIMS_CAP)
			c->bad = true;
		if (c->bad)
			return;
		wire_get_bytes(c, def->dim, def->nd);
		for (uint32 j = 0; j < def->nd; j++)
			if (def->dim[j] >= a->shape.ndims)
				c->bad = true;
		d->nk = def->nd;
	}
	nk = d->nk;
	ng = wire_get_var(c);
	d->overflow = wire_get_u8(c);
	if (c->bad || ng > sift_dim_limit(d))
	{
		c->bad = true;
		return;
	}
	if (ng > 0)
		sift_dim_size(a, d, (uint32) ng);
	for (uint32 g = 0; g < ng; g++)
	{
		int64	   *k = sift_rec_key(sift_dim_rec(&a->shape, d, g));
		const int64 *p = g == 0 ? NULL : sift_rec_key(sift_dim_rec(&a->shape, d, g - 1));

		for (uint32 j = 0; j < nk; j++)
		{
			uint64		v = wire_get_var(c);

			if (nk == 1)
				k[j] = p == NULL ? wire_unzig(v) : (int64) ((uint64) p[j] + v);
			else
				k[j] = (int64) ((p == NULL ? 0 : (uint64) p[j]) + (uint64) wire_unzig(v));
		}
	}
	for (uint32 g = 0; g < ng; g++)
		*sift_rec_cnt(sift_dim_rec(&a->shape, d, g), nk) = wire_get_var(c);
	if (flags & SIFT_SCUBE_COLUMNS)
	{
		get_columns(c, a, d, wire_dim_bins);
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
				if (wire_dim_bins && ((a->shape.bin_meas >> m) & 1))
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
get_dsets(WireCur *c, SiftScopeCubeAcc *a)
{
	for (uint32 d = 0; d < a->shape.ndsets; d++)
	{
		uint64		n = wire_get_var(c);
		uint32		prev = 0;
		uint32	   *ids;

		if (!c->bad && n == UINT64_MAX)
		{
			sift_scube_dset_append(a, d, NULL, 1);
			continue;
		}
		if (n > SIFT_SCOPE_DSET_CAP || n > (uint64) (c->end - c->p))
			c->bad = true;
		if (c->bad)
			return;
		ids = palloc(sizeof(uint32) * Max(n, 1));
		for (uint64 i = 0; i < n; i++)
		{
			uint64		v = wire_get_var(c);

			if (c->bad || (i > 0 && v == 0) || (i == 0 ? v : (uint64) prev + v) > UINT32_MAX)
			{
				c->bad = true;
				break;
			}
			ids[i] = prev = i == 0 ? (uint32) v : prev + (uint32) v;
		}
		if (!c->bad)
			sift_scube_dset_append(a, d, ids, (uint32) n);
		pfree(ids);
		if (c->bad)
			return;
	}
}

static bool
get_payload(const char *p, uint32 len, const SiftScopeCubeHeader *h, SiftScopeCubeAcc *a, bool distinct, bool want_dim_bins)
{
	WireCur		c;
	SiftScopeShape s = {0};
	int64		tb[2];
	uint32		nulls;
	const bool	wire_dim_bins = (h->flags & SIFT_SCUBE_DIM_BINS) != 0;

	wire_cur(&c, p, len);
	s.nmeas = h->nleaf_aggs;
	s.ndims = h->ndims;
	s.nrollups = h->nrollups;
	s.minmax = (h->flags & SIFT_SCUBE_MINMAX) != 0;
	memset(a, 0, sizeof(*a));
	a->shape = s;
	a->leaf = palloc0(sizeof(SiftScopeLeafAgg) * s.nmeas);
	a->row_count = h->row_count;
	a->has_time = wire_get_u8(&c);
	wire_get_bytes(&c, tb, sizeof(tb));
	a->time_min = tb[0];
	a->time_max = tb[1];
	for (uint32 d = 0; d < s.ndims; d++)
		a->dim[d].nk = 1;
	nulls = get_null_leaves(&c, h, &a->shape);
	for (uint32 m = 0; m < s.nmeas && !c.bad; m++)
		get_leaf(&c, &a->leaf[m], &a->shape, m, nulls, h->row_count);
	if (wire_dim_bins && a->shape.bin_meas == 0)
		c.bad = true;
	a->shape.dim_bins = wire_dim_bins && want_dim_bins && a->shape.bin_meas != 0;
	for (uint32 i = 0; i < s.ndims + s.nrollups && !c.bad; i++)
		get_dim(&c, a, i, h->flags, wire_dim_bins);
	if (!c.bad && (h->flags & SIFT_SCUBE_HAS_DSETS))
	{
		a->shape.ndsets = wire_get_u8(&c);
		if (a->shape.ndsets == 0 || a->shape.ndsets > SIFT_SCOPE_DSETS_CAP)
			c.bad = true;
		else if (distinct && !(h->flags & SIFT_SCUBE_DSET_FRAME))
			get_dsets(&c, a);
	}
	if (c.bad || ((distinct || (h->flags & SIFT_SCUBE_DSET_FRAME) || !(h->flags & SIFT_SCUBE_HAS_DSETS)) && c.p != c.end))
	{
		sift_scube_free(a);
		return false;
	}
	return true;
}

static bool
read_header(const SiftScopeSection *s, uint64 off, uint32 len, SiftScopeCubeHeader *h)
{
	if (len < sizeof(*h) || !sift_scope_bytes_fit(s, off, len))
		return false;
	sift_scope_bytes_read(s, off, sizeof(*h), h);
	if ((h->flags & ~SIFT_SCUBE_KNOWN) || h->nleaf_aggs > SIFT_SCOPE_MEAS_CAP ||
		h->ndims > SIFT_SCOPE_DIMS_CAP || h->nrollups > SIFT_SCOPE_ROLLUPS_CAP ||
		!!(h->flags & SIFT_SCUBE_HAS_ROLLUP) != (h->nrollups > 0))
		return false;
	if ((h->flags & (SIFT_SCUBE_DIM_BINS | SIFT_SCUBE_COLUMNS)) &&
		(!(h->flags & SIFT_SCUBE_SPARSE_DIM) || (h->ndims == 0 && h->nrollups == 0)))
		return false;
	if (h->flags & SIFT_SCUBE_DSET_FRAME)
		return (h->flags & SIFT_SCUBE_HAS_DSETS) && h->comp_len < len - sizeof(*h);
	return h->comp_len == len - sizeof(*h);
}

bool
sift_scube_read_needs(const SiftScopeSection *s, uint64 off, uint32 len, bool distinct, bool dim_bins, SiftScopeCubeAcc *a)
{
	SiftScopeCubeHeader h;
	const char *p;
	char	   *owned;
	bool		ok;

	if (!read_header(s, off, len, &h))
		return false;
	len -= sizeof(h);
	p = sift_scope_bytes_view(s, off + sizeof(h), distinct ? len : h.comp_len, &owned);
	if (!(h.flags & SIFT_SCUBE_LZ4))
		ok = h.comp_len == h.raw_len && get_payload(p, h.raw_len, &h, a, distinct, dim_bins);
	/* LZ4 cannot expand more than 255 to 1: a longer claim is a damaged header, and the buffer below is never larger than the bytes can fill */
	else if (h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len || !sift_colz_available(SIFT_CC_ALG_LZ4))
		ok = false;
	else
	{
		char	   *raw = palloc(h.raw_len);

		ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, p, h.comp_len, raw, h.raw_len) && get_payload(raw, h.raw_len, &h, a, distinct, dim_bins);
		pfree(raw);
	}
	if (ok && distinct && (h.flags & SIFT_SCUBE_DSET_FRAME))
	{
		WireCur		c;

		wire_cur(&c, p + h.comp_len, len - h.comp_len);
		get_dsets(&c, a);
		ok = !c.bad && c.p == c.end;
		if (!ok)
			sift_scube_free(a);
	}
	if (owned != NULL)
		pfree(owned);
	return ok;
}

bool
sift_scube_read_bytes(const char *p, uint32 len, SiftScopeCubeAcc *a, bool distinct, bool dim_bins)
{
	const SiftScopeSection s = {.p = p,.len = len};

	return sift_scube_read_needs(&s, 0, len, distinct, dim_bins, a);
}

bool sift_scube_read(const char *p, uint32 len, SiftScopeCubeAcc *a) { return sift_scube_read_bytes(p, len, a, true, true); }

static bool
get_leaf_nn(const char *p, uint32 len, const SiftScopeCubeHeader *h, uint32 meas_mask,
			uint64 *nnull_out, uint16 *zflags_out)
{
	WireCur		c;
	SiftScopeShape shape = {0};
	int64		tb[2];
	uint32		nulls, rem = meas_mask;

	wire_cur(&c, p, len);
	(void) wire_get_u8(&c);
	wire_get_bytes(&c, tb, sizeof(tb));
	nulls = get_null_leaves(&c, h, &shape);
	for (uint32 m = 0; m < h->nleaf_aggs && !c.bad; m++)
	{
		SiftScopeLeafAgg l;

		get_leaf(&c, &l, &shape, m, nulls, h->row_count);
		zflags_out[m] = l.zflags;
		nnull_out[m] = l.nnull;
		if (meas_mask != 0)
		{
			rem &= ~(UINT32_C(1) << m);
			if (rem == 0)
				break;
		}
	}
	return !c.bad;
}

bool
sift_scube_read_leaf_nn(const char *p, uint32 len, uint32 meas_mask,
						uint64 *row_count_out, uint64 *nnull_out,
						uint16 *zflags_out, uint16 *nmeas_out)
{
	SiftScopeCubeHeader h;
	char		sbuf[4096];
	char	   *raw;
	bool		ok;

	if (!read_header(&(SiftScopeSection) {.p = p,.len = len}, 0, len, &h))
		return false;
	*row_count_out = h.row_count;
	*nmeas_out = h.nleaf_aggs;
	if (!(h.flags & SIFT_SCUBE_LZ4))
		return h.comp_len == h.raw_len && get_leaf_nn(p + sizeof(h), h.raw_len, &h, meas_mask, nnull_out, zflags_out);
	if (h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len || !sift_colz_available(SIFT_CC_ALG_LZ4))
		return false;
	raw = h.raw_len <= sizeof(sbuf) ? sbuf : palloc(h.raw_len);
	ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, p + sizeof(h), h.comp_len, raw, h.raw_len) &&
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

	sift_scube_sort(a);
	appendBinaryStringInfo(out, &a->shape, sizeof(a->shape));
	appendBinaryStringInfo(out, &a->row_count, sizeof(a->row_count));
	appendBinaryStringInfo(out, &a->time_min, sizeof(a->time_min));
	appendBinaryStringInfo(out, &a->time_max, sizeof(a->time_max));
	appendBinaryStringInfo(out, &a->has_time, sizeof(a->has_time));
	appendBinaryStringInfo(out, &a->null_leaves, sizeof(a->null_leaves));
	if (a->leaf != NULL)
		appendBinaryStringInfo(out, a->leaf, sizeof(*a->leaf) * (a->shape.nmeas - sift_pc64(a->null_leaves)));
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
		const uint32 *ids = overflow ? NULL : sift_scube_dset_ids(a, s, &n);

		n = overflow ? UINT32_MAX : ids == NULL ? 0 : n;
		appendBinaryStringInfo(out, &n, sizeof(n));
		if (!overflow && n > 0)
			appendBinaryStringInfo(out, ids, sizeof(uint32) * n);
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
		raw_take(&c, &a->time_max, sizeof(a->time_max)) && raw_take(&c, &a->has_time, sizeof(a->has_time)) &&
		raw_take(&c, &a->null_leaves, sizeof(a->null_leaves)) && ((uint64) a->null_leaves >> shape.nmeas) == 0;
	if (ok)
	{
		const Size bytes = sizeof(*a->leaf) * (shape.nmeas - sift_pc64(a->null_leaves));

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
		else if (ok && n > 0 && (ok = (ids = raw_take(&c, NULL, sizeof(uint32) * (Size) n)) != NULL))
		{
			uint32	   *v = palloc(sizeof(uint32) * n);

			sift_scube_dset_append(a, s, memcpy(v, ids, sizeof(uint32) * n), n);
			pfree(v);
		}
	}
	return ok && c.p == c.end;
}
