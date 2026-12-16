/*
 * agg/star/intersect.c - multi-column key-tuple intersection across strict fact-filtering
 * dimensions of a star join before projecting to per-column pushes and zone tests (agg/star/intersect.h).
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/scalar.h"
#include "agg/star/dense.h"
#include "agg/star/int.h"
#include "agg/star/intersect.h"
#include "agg/star/keys.h"
#include "core/cmp.h"

#define SIFT_INTERSECT_MAX_HT_CAP	262144U
#define SIFT_INTERSECT_MAX_BYTES	(4 * 1024 * 1024)
#define SIFT_INTERSECT_MAX_KEEP		(256 * 1024)

typedef struct IntersectPushKey
{
	const SiftStarDim *dim;
	int			k;
} IntersectPushKey;

typedef struct SubsetFilter
{
	int			dim_idx;
	int			map[SIFT_STAR_MAX_KEYS];
} SubsetFilter;

static bool
keys_match(const SiftAggXDim *xa, const SiftStarDim *a, int ka,
		   const SiftAggXDim *xb, const SiftStarDim *b, int kb)
{
	const uint32 ma = a->shape.date_to_ts_mask | a->shape.dim_date_to_ts_mask;
	const uint32 mb = b->shape.date_to_ts_mask | b->shape.dim_date_to_ts_mask;

	if (xa->kx[ka] != 0 || xb->kx[kb] != 0 || xa->fsrc[ka] != xb->fsrc[kb])
		return false;
	if (xa->fsrc[ka] == SAGG_SRC_ATTR)
	{
		if (xa->fatt[ka] != xb->fatt[kb])
			return false;
	}
	else if (xa->fsrc[ka] == SAGG_SRC_ELEM)
	{
		if (xa->fslot[ka] != xb->fslot[kb])
			return false;
	}
	else if (xa->fsrc[ka] == SAGG_SRC_DIM)
	{
		if (xa->fdim[ka] != xb->fdim[kb] || xa->fslot[ka] != xb->fslot[kb])
			return false;
	}
	else
		return false;
	if (a->shape.kcls[ka] != b->shape.kcls[kb])
		return false;
	if (((a->shape.null_safe >> ka) & 1) || ((b->shape.null_safe >> kb) & 1))
		return false;
	if (((ma >> ka) & 1) != ((mb >> kb) & 1))
		return false;
	if (a->shape.kcls[ka] == SSC_STR && (xa->ftype[ka] != xb->ftype[kb] || xa->ktype[ka] != xb->ktype[kb]))
		return false;
	return true;
}

typedef struct IntersectCtx
{
	const SiftAggExt *x;
	const SiftStarDim *dim;
	bool		pushes[SIFT_STAR_MAX_DIMS];
	bool		eligible[SIFT_STAR_MAX_DIMS];
	uint64		budget;
} IntersectCtx;

static void
init_ctx(const SiftStarIntersectIn *in, IntersectCtx *ctx)
{
	ctx->x = in->x;
	ctx->dim = in->dim;
	ctx->budget = in->budget;
	for (int d = 0; d < in->x->ndims; d++)
	{
		const SiftStarDim *dm = &in->dim[d];

		ctx->pushes[d] = in->pushes[d];
		ctx->eligible[d] = ctx->pushes[d] && in->have[d] && in->found[d] == NULL && dm->lazy == NULL &&
			!sift_star_period(in->x->dim[d].mode) && !sift_star_keeps_fact(dm->shape.mode) &&
			!sift_star_anti(dm->shape.mode) && dm->shape.nkeys > 0 && dm->ndistinct > 0;
	}
}

/* True when every key of db matches a key of da; map[kb] = matching ka in da. */
static bool
map_subset(const IntersectCtx *in, int da, int db, int *map)
{
	const SiftAggXDim *xa = &in->x->dim[da],
			   *xb = &in->x->dim[db];
	const SiftStarDim *a = &in->dim[da],
			   *b = &in->dim[db];

	for (int kb = 0; kb < b->shape.nkeys; kb++)
	{
		int			ka;

		for (ka = 0; ka < a->shape.nkeys; ka++)
			if (keys_match(xa, a, ka, xb, b, kb))
				break;
		if (ka == a->shape.nkeys)
			return false;
		map[kb] = ka;
	}
	return true;
}

static bool
same_key_set(const IntersectCtx *in, int da, int db)
{
	int			m1[SIFT_STAR_MAX_KEYS],
				m2[SIFT_STAR_MAX_KEYS];

	return map_subset(in, da, db, m1) && map_subset(in, db, da, m2);
}

/* Common key columns shared by da and db; returns count. */
static int
map_overlap(const IntersectCtx *in, int da, int db, int *ka_out, int *kb_out)
{
	const SiftAggXDim *xa = &in->x->dim[da],
			   *xb = &in->x->dim[db];
	const SiftStarDim *a = &in->dim[da],
			   *b = &in->dim[db];
	int			nc = 0;

	for (int ka = 0; ka < a->shape.nkeys; ka++)
	{
		for (int kb = 0; kb < b->shape.nkeys; kb++)
		{
			if (keys_match(xa, a, ka, xb, b, kb))
			{
				ka_out[nc] = ka;
				kb_out[nc] = kb;
				nc++;
				break;
			}
		}
	}
	return nc;
}

static inline uint64
dim_key_val(const SiftStarDim *d, int k, uint32 row)
{
	return d->dense ? (uint64) (d->dbase + (int64) row) : d->col[k][row];
}

static inline uint64
tuple_hash(const SiftStarDim *d, uint32 row, const int *cols, int ncols)
{
	uint64		h = 0;

	for (int c = 0; c < ncols; c++)
	{
		const int	k = cols[c];
		const uint64 kh = d->shape.kcls[k] == SSC_STR
			? sift_star_hash_bytes64(d->arena + d->col[k][row], d->len[k][row])
			: sift_star_mix64(dim_key_val(d, k, row));

		h = sift_star_mix64(h * 31 + kh);
	}
	return h;
}

static inline bool
tuples_equal(const SiftStarDim *a, uint32 ra, const int *ca,
			 const SiftStarDim *b, uint32 rb, const int *cb, int ncols)
{
	for (int c = 0; c < ncols; c++)
	{
		const int	ka = ca[c],
					kb = cb[c];

		if (!b->dense && b->null[kb][rb])
			return false;
		if (b->shape.kcls[kb] == SSC_STR)
		{
			const uint32 la = a->len[ka][ra];

			if (la != b->len[kb][rb] || (la > 0 && memcmp(a->arena + a->col[ka][ra], b->arena + b->col[kb][rb], la) != 0))
				return false;
		}
		else if (dim_key_val(a, ka, ra) != dim_key_val(b, kb, rb))
			return false;
	}
	return true;
}

/* Probe b's existing hash/dense index using row ra of a (whose keys cover b's keys via map). */
static bool
probe_subset(const SiftStarDim *a, uint32 ra, const SiftStarDim *b, const int *map)
{
	int			bcols[SIFT_STAR_MAX_KEYS];
	uint64		h;

	if (b->dense)
		return sift_star_dense_row(b, (int64) dim_key_val(a, map[0], ra)) != 0;
	for (int kb = 0; kb < b->shape.nkeys; kb++)
		bcols[kb] = kb;
	h = tuple_hash(a, ra, map, b->shape.nkeys);
	for (uint32 slot = (uint32) h & (b->ht_cap - 1); b->head[slot] != 0; slot = (slot + 1) & (b->ht_cap - 1))
	{
		if (tuples_equal(a, ra, map, b, b->head[slot] - 1, bcols, b->shape.nkeys))
			return true;
	}
	return false;
}

static bool
probe_all_subsets(const IntersectCtx *in, const SiftStarDim *a, uint32 ra,
				  const SubsetFilter *subs, int nsubs)
{
	for (int s = 0; s < nsubs; s++)
		if (!probe_subset(a, ra, &in->dim[subs[s].dim_idx], subs[s].map))
			return false;
	return true;
}

/* Build a bounded temporary hash set of b's distinct tuples on bcols[0..nc-1]; NULL if over budget. */
static uint32 *
build_overlap_ht(const SiftStarDim *b, const int *bcols, int nc, uint64 budget, uint32 *ht_cap_out)
{
	const uint64 lim = Min(budget / 4, (uint64) SIFT_INTERSECT_MAX_BYTES);
	uint32		cap = 16;
	uint32	   *ht;

	if (b->dense || b->ndistinct == 0)
		return NULL;
	while (cap < b->ndistinct * 2 && cap < SIFT_INTERSECT_MAX_HT_CAP)
		cap *= 2;
	if ((uint64) cap < (uint64) b->ndistinct * 2 || (uint64) cap * sizeof(uint32) > lim)
		return NULL;
	/* check-memory: allow bounded by Min(budget / 4, SIFT_INTERSECT_MAX_BYTES) and SIFT_INTERSECT_MAX_HT_CAP */
	ht = palloc0((Size) cap * sizeof(uint32));
	for (uint32 s = 0; s < b->ht_cap; s++)
	{
		uint32		rb,
					at;

		if (b->head[s] == 0)
			continue;
		rb = b->head[s] - 1;
		at = (uint32) tuple_hash(b, rb, bcols, nc) & (cap - 1);
		while (ht[at] != 0 && !tuples_equal(b, ht[at] - 1, bcols, b, rb, bcols, nc))
			at = (at + 1) & (cap - 1);
		if (ht[at] == 0)
			ht[at] = rb + 1;
	}
	*ht_cap_out = cap;
	return ht;
}

static bool
probe_overlap_ht(const SiftStarDim *a, uint32 ra, const int *acols,
				 const SiftStarDim *b, const int *bcols, int nc,
				 const uint32 *ht, uint32 ht_cap)
{
	uint32		at = (uint32) tuple_hash(a, ra, acols, nc) & (ht_cap - 1);

	while (ht[at] != 0)
	{
		if (tuples_equal(a, ra, acols, b, ht[at] - 1, bcols, nc))
			return true;
		at = (at + 1) & (ht_cap - 1);
	}
	return false;
}

/* Mark non-representative dims in equal-key-set equivalence classes as dominated. */
static void
find_dominated(const IntersectCtx *in, bool *dominated)
{
	const int	nd = in->x->ndims;

	memset(dominated, 0, sizeof(bool) * (Size) nd);
	for (int d = 0; d < nd; d++)
	{
		if (!in->eligible[d] || dominated[d] || in->dim[d].shape.nkeys < 2)
			continue;
		for (int e = d + 1; e < nd; e++)
		{
			if (!in->eligible[e] || dominated[e] || in->dim[e].shape.nkeys < 2 || !same_key_set(in, d, e))
				continue;
			if (in->dim[e].ndistinct < in->dim[d].ndistinct)
			{
				dominated[d] = true;
				break;
			}
			dominated[e] = true;
		}
	}
}

/* Collect subset filters (K(e) <= K(d)) for dim d. */
static int
collect_subsets(const IntersectCtx *in, int d, SubsetFilter *subs)
{
	int			nsubs = 0;

	for (int e = 0; e < in->x->ndims; e++)
	{
		if (e == d || !in->eligible[e])
			continue;
		if (map_subset(in, d, e, subs[nsubs].map))
			subs[nsubs++].dim_idx = e;
	}
	return nsubs;
}

static int
col_key_cmp(const void *a, const void *b, void *arg)
{
	const IntersectPushKey *key = arg;
	const SiftStarDim *d = key->dim;
	const int	k = key->k;
	const uint32 i = *(const uint32 *) a,
				j = *(const uint32 *) b;

	if (d->shape.kcls[k] != SSC_STR)
		return sift_i64_cmp(d->col[k][i], d->col[k][j]);
	{
		const uint32 ni = d->len[k][i],
					nj = d->len[k][j];

		return ni != nj ? (ni < nj ? -1 : 1) : ni == 0 ? 0 : memcmp(d->arena + d->col[k][i], d->arena + d->col[k][j], ni);
	}
}

static uint64
col_val_hash(const SiftStarDim *d, int k, uint32 i)
{
	if (d->shape.kcls[k] == SSC_STR)
		return sift_star_hash_bytes64(d->arena + d->col[k][i], d->len[k][i]);
	return sift_star_mix64(d->col[k][i]);
}

static bool
col_val_eq(const SiftStarDim *d, int k, uint32 a, uint32 b)
{
	if (d->shape.kcls[k] == SSC_STR)
	{
		const uint32 la = d->len[k][a];

		return la == d->len[k][b] && (la == 0 || memcmp(d->arena + d->col[k][a], d->arena + d->col[k][b], la) == 0);
	}
	return d->col[k][a] == d->col[k][b];
}

/* Project surviving hash-table slots of d onto column k (using keep bitmap if non-NULL, else probing subs on the fly). */
static SiftStarPush
project_hash_col(const IntersectCtx *in, const SiftStarDim *d, int k,
				 const uint64 *keep, const SubsetFilter *subs, int nsubs, bool is_empty)
{
	const SiftStarShape *sh = &d->shape;
	const bool	is_int = sh->kcls[k] == SSC_INT;
	const uint32 exact_max = sift_star_exact_max(sh->budget);
	IntersectPushKey key = {d, k};
	SiftStarPush push = {.kind = is_int ? SSP_RANGE : SSP_NONE,.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};
	uint32		ht_cap = 256,
				rows_cap = Min(exact_max, (uint32) 128),
				n = 0;
	uint32	   *ht,
			   *rows;
	bool		overflow = false,
				any = false;

	if (is_empty)
		return (SiftStarPush) {.kind = SSP_EXACT,.empty = true};
	if (((sh->null_safe | sh->date_to_ts_mask | sh->dim_date_to_ts_mask) >> k) & 1)
		return (SiftStarPush) {.kind = SSP_NONE};
	if (sh->kcls[k] == SSC_F64)
		return (SiftStarPush) {.kind = SSP_NONE};
	/* check-memory: allow bounded by sift_star_exact_max(sh->budget) <= 65536 */
	ht = palloc0((Size) ht_cap * sizeof(uint32));
	rows = palloc((Size) Max(rows_cap, 1) * sizeof(uint32));
	for (uint32 slot = 0; slot < d->ht_cap; slot++)
	{
		uint32		i,
					at;

		if (d->head[slot] == 0)
			continue;
		if (keep != NULL)
		{
			if (((keep[slot >> 6] >> (slot & 63)) & 1) == 0)
				continue;
		}
		else if (!probe_all_subsets(in, d, d->head[slot] - 1, subs, nsubs))
			continue;
		i = d->head[slot] - 1;
		any = true;
		if (is_int)
		{
			push.lo = Min(push.lo, (int64) d->col[k][i]);
			push.hi = Max(push.hi, (int64) d->col[k][i]);
		}
		if (overflow)
			continue;
		at = (uint32) col_val_hash(d, k, i) & (ht_cap - 1);
		while (ht[at] != 0 && !col_val_eq(d, k, ht[at] - 1, i))
			at = (at + 1) & (ht_cap - 1);
		if (ht[at] != 0)
			continue;
		if (n >= exact_max)
		{
			overflow = true;
			if (!is_int)
				break;
			continue;
		}
		if (n * 10 >= ht_cap * 7)
		{
			const uint32 ncap = ht_cap * 2;
			/* check-memory: allow bounded by exact_max <= 65536 */
			uint32	   *nht = palloc0((Size) ncap * sizeof(uint32));

			for (uint32 j = 0; j < n; j++)
			{
				uint32		nat = (uint32) col_val_hash(d, k, rows[j]) & (ncap - 1);

				while (nht[nat] != 0)
					nat = (nat + 1) & (ncap - 1);
				nht[nat] = rows[j] + 1;
			}
			pfree(ht);
			ht = nht;
			ht_cap = ncap;
			at = (uint32) col_val_hash(d, k, i) & (ht_cap - 1);
			while (ht[at] != 0)
				at = (at + 1) & (ht_cap - 1);
		}
		ht[at] = i + 1;
		if (n == rows_cap)
		{
			rows_cap = Min(exact_max, rows_cap * 2);
			/* check-memory: allow bounded by exact_max <= 65536 */
			rows = repalloc(rows, (Size) rows_cap * sizeof(uint32));
		}
		rows[n++] = i;
	}
	pfree(ht);
	if (!any)
	{
		pfree(rows);
		return (SiftStarPush) {.kind = SSP_EXACT,.empty = true};
	}
	if (overflow)
	{
		pfree(rows);
		return push;
	}
	qsort_arg(rows, n, sizeof(uint32), col_key_cmp, &key);
	push.kind = SSP_EXACT;
	push.rows = rows;
	push.nkeys = n;
	return push;
}

/* Build surviving-slot bitset for hash dim d against subs and any >=2-key partial overlaps; sets *any_out and *used_out. */
static uint64 *
build_keep_bits(const IntersectCtx *in, int d, const SubsetFilter *subs, int nsubs,
				bool *any_out, bool *used_out)
{
	const SiftStarDim *a = &in->dim[d];
	const uint64 nwords = ((uint64) a->ht_cap + 63) / 64;
	const uint64 keep_lim = Min(in->budget / 16, (uint64) SIFT_INTERSECT_MAX_KEEP);
	uint64	   *keep = NULL;
	bool		used = nsubs > 0;
	bool		any = false;

	if (a->dense)
	{
		*used_out = nsubs > 0;
		*any_out = true;
		return NULL;
	}
	/* Check if keep bitset fits under budget. */
	if (nwords * sizeof(uint64) <= keep_lim)
	{
		/* check-memory: allow bounded by Min(in->budget / 16, SIFT_INTERSECT_MAX_KEEP) */
		keep = palloc0((Size) Max(nwords, 1) * sizeof(uint64));
		for (uint32 s = 0; s < a->ht_cap; s++)
		{
			if (a->head[s] == 0)
				continue;
			if (nsubs == 0 || probe_all_subsets(in, a, a->head[s] - 1, subs, nsubs))
			{
				keep[s >> 6] |= UINT64_C(1) << (s & 63);
				any = true;
			}
		}
	}
	else if (nsubs > 0)
	{
		/* Over keep_lim: probe on the fly without allocating keep bitset. */
		for (uint32 s = 0; s < a->ht_cap; s++)
		{
			if (a->head[s] != 0 && probe_all_subsets(in, a, a->head[s] - 1, subs, nsubs))
			{
				any = true;
				break;
			}
		}
		*used_out = true;
		*any_out = any;
		return NULL;
	}

	/* Apply partial overlaps (>= 2 shared keys, neither a subset of the other) under budget. */
	if (keep != NULL && any)
	{
		for (int e = 0; e < in->x->ndims && any; e++)
		{
			int			acols[SIFT_STAR_MAX_KEYS],
						bcols[SIFT_STAR_MAX_KEYS];
			int			nc;
			uint32		ht_cap = 0;
			uint32	   *ht;

			if (e == d || !in->eligible[e] || in->dim[e].dense)
				continue;
			nc = map_overlap(in, d, e, acols, bcols);
			if (nc < 2 || nc == in->dim[e].shape.nkeys)
				continue;		/* < 2 is single-col; == e.nkeys already handled by subs */
			ht = build_overlap_ht(&in->dim[e], bcols, nc, in->budget, &ht_cap);
			if (ht == NULL)
				continue;
			used = true;
			any = false;
			for (uint32 s = 0; s < a->ht_cap; s++)
			{
				if (((keep[s >> 6] >> (s & 63)) & 1) == 0)
					continue;
				if (probe_overlap_ht(a, a->head[s] - 1, acols, &in->dim[e], bcols, nc, ht, ht_cap))
					any = true;
				else
					keep[s >> 6] &= ~(UINT64_C(1) << (s & 63));
			}
			pfree(ht);
		}
	}
	if (!used && keep != NULL)
	{
		pfree(keep);
		keep = NULL;
	}
	*used_out = used;
	*any_out = used ? any : true;
	return keep;
}

bool
sift_star_intersect_empty(const SiftStarIntersectIn *raw_in)
{
	IntersectCtx ctx;
	const IntersectCtx *in = &ctx;
	const int	nd = raw_in->x->ndims;
	int			nelig = 0;
	bool		dominated[SIFT_STAR_MAX_DIMS];

	init_ctx(raw_in, &ctx);

	for (int d = 0; d < nd; d++)
		nelig += in->eligible[d] ? 1 : 0;
	if (nelig < 2)
		return false;
	find_dominated(in, dominated);
	for (int d = 0; d < nd; d++)
	{
		SubsetFilter subs[SIFT_STAR_MAX_DIMS];
		int			nsubs;

		if (!in->eligible[d] || dominated[d] || in->dim[d].shape.nkeys < 2 || in->dim[d].dense)
			continue;
		nsubs = collect_subsets(in, d, subs);
		if (nsubs > 0)
		{
			const SiftStarDim *a = &in->dim[d];
			bool		any = false;

			for (uint32 s = 0; s < a->ht_cap; s++)
				if (a->head[s] != 0 && probe_all_subsets(in, a, a->head[s] - 1, subs, nsubs))
				{
					any = true;
					break;
				}
			if (!any)
				return true;
		}
		/* Check >= 2-key partial overlaps with later dims e > d. */
		if (!in->dim[d].dense)
		{
			for (int e = d + 1; e < nd; e++)
			{
				int			acols[SIFT_STAR_MAX_KEYS],
							bcols[SIFT_STAR_MAX_KEYS];
				int			nc;
				const SiftStarDim *small,
						   *big;
				const int  *scols,
						   *bicols;
				uint32		ht_cap = 0;
				uint32	   *ht;
				bool		any = false;

				if (!in->eligible[e] || dominated[e] || in->dim[e].dense)
					continue;
				nc = map_overlap(in, d, e, acols, bcols);
				if (nc < 2 || nc == in->dim[d].shape.nkeys || nc == in->dim[e].shape.nkeys)
					continue;
				if (in->dim[d].ndistinct <= in->dim[e].ndistinct)
				{
					small = &in->dim[d];
					big = &in->dim[e];
					scols = acols;
					bicols = bcols;
				}
				else
				{
					small = &in->dim[e];
					big = &in->dim[d];
					scols = bcols;
					bicols = acols;
				}
				ht = build_overlap_ht(small, scols, nc, in->budget, &ht_cap);
				if (ht == NULL)
					continue;
				for (uint32 s = 0; s < big->ht_cap; s++)
				{
					if (big->head[s] != 0 && probe_overlap_ht(big, big->head[s] - 1, bicols, small, scols, nc, ht, ht_cap))
					{
						any = true;
						break;
					}
				}
				pfree(ht);
				if (!any)
					return true;
			}
		}
	}
	return false;
}

static bool
emit_col_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftAggSrc src, bool fit,
			  SiftStarPush raw, int *slot, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push, int *n)
{
	SiftStarPush out;

	if (fit)
	{
		if (!sift_agg_star_fit_raw_push(xd, d, k, raw, &out))
			return false;
	}
	else
	{
		if (raw.kind == SSP_NONE)
			return false;
		out = raw;
	}
	slot[*n] = src == SAGG_SRC_ATTR ? xd->fatt[k] : xd->fslot[k];
	if (xdim != NULL)
		xdim[*n] = xd;
	dim[*n] = d;
	key[*n] = k;
	push[(*n)++] = out;
	return true;
}

int
sift_star_intersect_pushes(const SiftStarIntersectIn *raw_in, SiftAggSrc src, bool fit, int *slot,
						   const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push)
{
	IntersectCtx ctx;
	const IntersectCtx *in = &ctx;
	const int	nd = raw_in->x->ndims;
	bool		dominated[SIFT_STAR_MAX_DIMS];
	int			n = 0;

	init_ctx(raw_in, &ctx);

	find_dominated(in, dominated);
	for (int d = 0; d < nd; d++)
	{
		const SiftAggXDim *xd = &in->x->dim[d];
		const SiftStarDim *dm = &in->dim[d];
		SubsetFilter subs[SIFT_STAR_MAX_DIMS];
		int			nsubs = 0;
		bool		any = true,
					used = false;
		uint64	   *keep = NULL;

		if (!in->pushes[d] || dominated[d])
			continue;
		if (in->eligible[d] && dm->shape.nkeys >= 2 && !dm->dense)
		{
			nsubs = collect_subsets(in, d, subs);
			keep = build_keep_bits(in, d, subs, nsubs, &any, &used);
		}
		for (int k = 0; k < xd->nkeys; k++)
		{
			SiftStarPush out;

			if (xd->fsrc[k] != src || xd->kx[k] != 0)
				continue;
			if (!used && fit)
			{
				if (!sift_agg_star_fit_push(xd, dm, k, &out))
					continue;
				slot[n] = src == SAGG_SRC_ATTR ? xd->fatt[k] : xd->fslot[k];
				if (xdim != NULL)
					xdim[n] = xd;
				dim[n] = dm;
				key[n] = k;
				push[n++] = out;
				continue;
			}
			out = !used ? sift_star_push(dm, k) : project_hash_col(in, dm, k, keep, subs, nsubs, !any);
			emit_col_push(xd, dm, k, src, fit, out, slot, xdim, dim, key, push, &n);
		}
		if (keep != NULL)
			pfree(keep);
	}
	return n;
}
