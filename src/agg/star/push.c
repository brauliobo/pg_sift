/*
 * agg/star/push.c - what the keys a dimension holds prove of the scan of the fact table (sift_star_push, agg/star/star.h).
 */
#include "core/host.h"

#include "core/cmp.h"

#include "agg/scalar.h"
#include "agg/star/dense.h"
#include "agg/star/int.h"
#include "agg/star/star.h"

typedef struct PushKey
{
	const SiftStarDim *dim;
	int			k;
} PushKey;

typedef struct GapSpan
{
	uint64		gap;
	int			idx;
} GapSpan;

static int
gap_cmp_desc(const void *a, const void *b)
{
	const GapSpan *x = a,
			   *y = b;

	if (x->gap != y->gap)
		return x->gap > y->gap ? -1 : 1;
	return x->idx < y->idx ? -1 : x->idx > y->idx;
}

int
sift_star_coalesce_ranges(SiftStarRange *ranges, int nr, int max_ranges)
{
	const int	ngaps = nr - 1;
	GapSpan    *gaps;
	bool	   *keep;
	int			out = 0;

	if (nr <= max_ranges || max_ranges < 1)
		return nr;
	if (max_ranges == 1)
	{
		ranges[0].hi = ranges[nr - 1].hi;
		return 1;
	}
	gaps = palloc((Size) ngaps * sizeof(GapSpan));
	keep = palloc0((Size) ngaps * sizeof(bool));
	for (int i = 0; i < ngaps; i++)
		gaps[i] = (GapSpan) {(uint64) ranges[i + 1].lo - (uint64) ranges[i].hi, i};
	qsort(gaps, (size_t) ngaps, sizeof(GapSpan), gap_cmp_desc);
	for (int i = 0; i < max_ranges - 1; i++)
		keep[gaps[i].idx] = true;
	for (int i = 0; i < ngaps; i++)
	{
		if (keep[i])
			ranges[++out] = ranges[i + 1];
		else
			ranges[out].hi = Max(ranges[out].hi, ranges[i + 1].hi);
	}
	pfree(gaps);
	pfree(keep);
	return out + 1;
}

static int
key_cmp(const void *a, const void *b, void *arg)
{
	const PushKey *key = arg;
	const SiftStarDim *d = key->dim;
	const int	k = key->k;
	const uint32 i = *(const uint32 *) a,
				j = *(const uint32 *) b;

	if (d->shape.kcls[k] != SSC_STR)
		return sift_i64_cmp(d->col[k][i], d->col[k][j]);
	const uint32 ni = d->len[k][i],
				nj = d->len[k][j];

	return ni != nj ? (ni < nj ? -1 : 1) : ni == 0 ? 0 : memcmp(d->arena + d->col[k][i], d->arena + d->col[k][j], ni);
}

void
sift_star_keep_exact(SiftStarDim *d)
{
	const uint64 half = d->shape.budget / 2,
				room = d->shape.budget == 0 ? (uint64) SIFT_STAR_EXACT_MAX * SIFT_STAR_EXACT_KEY_BYTES : half > d->bytes ? half - d->bytes : 0;
	uint32		n = 0,
				m = 0;

	if ((d->shape.mode != SAGG_J_INNER_EQUI && d->shape.mode != SAGG_J_SEMI_EQUI) || d->shape.nkeys == 0 || d->shape.kcls[0] != SSC_INT || d->ndistinct == 0 ||
		(d->shape.null_safe & 1) || (d->shape.date_to_ts_mask & 1) || (d->shape.dim_date_to_ts_mask & 1) ||
		(uint64) d->ndistinct * SIFT_STAR_EXACT_KEY_BYTES > room)
		return;
	/* check-memory: allow bounded by the room half of d->shape.budget leaves past the table (SIFT_STAR_EXACT_KEY_BYTES a key) */
	d->exact = palloc((Size) d->ndistinct * sizeof(int64));
	if (d->dense)
		for (uint64 s = sift_star_dense_next(d, 0); s < d->dcap; s = sift_star_dense_next(d, s + 1))
			d->exact[n++] = d->dbase + (int64) s;
	else
	{
		for (uint32 slot = 0; slot < d->ht_cap; slot++)
			if (d->head[slot] != 0)
				d->exact[n++] = (int64) d->col[0][d->head[slot] - 1];
		sift_sort_i64(d->exact, n);
	}
	for (uint32 i = 0; i < n; i++)
		if (m == 0 || d->exact[i] != d->exact[m - 1])
			d->exact[m++] = d->exact[i];
	d->exact = repalloc(d->exact, Max(m, 1) * sizeof(int64));
	d->nexact = m;
	d->bytes += (uint64) Max(m, 1) * sizeof(int64);
}

static uint64
col_hash(const SiftStarDim *d, int k, uint32 i)
{
	if (d->shape.kcls[k] == SSC_STR)
		return sift_star_hash_bytes64(d->arena + d->col[k][i], d->len[k][i]);
	return sift_star_mix64(d->col[k][i]);
}

static bool
col_eq(const SiftStarDim *d, int k, uint32 a, uint32 b)
{
	if (d->shape.kcls[k] == SSC_STR)
	{
		const uint32 la = d->len[k][a];

		return la == d->len[k][b] && (la == 0 || memcmp(d->arena + d->col[k][a], d->arena + d->col[k][b], la) == 0);
	}
	return d->col[k][a] == d->col[k][b];
}

SiftStarPush
sift_star_push_hash_col(const SiftStarDim *d, int k, SiftStarSlotPred pred, void *pred_ctx, bool track_empty)
{
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	const uint32 exact_max = sift_star_exact_max(d->shape.budget);
	PushKey		key = {d, k};
	SiftStarPush push = {.kind = is_int ? SSP_RANGE : SSP_NONE,.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};
	uint32		ht_cap = 256,
				rows_cap = Min(exact_max, (uint32) 128),
				n = 0;
	/* check-memory: allow bounded by sift_star_exact_max(d->shape.budget) <= 65536 */
	uint32	   *ht = palloc0((Size) ht_cap * sizeof(uint32));
	uint32	   *rows = palloc((Size) Max(rows_cap, 1) * sizeof(uint32));
	bool		overflow = false,
				any = false;

	for (uint32 slot = 0; slot < d->ht_cap; slot++)
	{
		uint32		i;

		if (d->head[slot] == 0)
			continue;
		i = d->head[slot] - 1;
		if (pred != NULL && !pred(slot, i, pred_ctx))
			continue;
		any = true;
		if (is_int)
		{
			push.lo = Min(push.lo, (int64) d->col[k][i]);
			push.hi = Max(push.hi, (int64) d->col[k][i]);
		}
		if (overflow)
			continue;
		{
			uint32		at = (uint32) col_hash(d, k, i) & (ht_cap - 1);

			while (ht[at] != 0 && !col_eq(d, k, ht[at] - 1, i))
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
					uint32		nat = (uint32) col_hash(d, k, rows[j]) & (ncap - 1);

					while (nht[nat] != 0)
						nat = (nat + 1) & (ncap - 1);
					nht[nat] = rows[j] + 1;
				}
				pfree(ht);
				ht = nht;
				ht_cap = ncap;
				at = (uint32) col_hash(d, k, i) & (ht_cap - 1);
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
	}
	pfree(ht);
	if (track_empty && !any)
	{
		pfree(rows);
		return (SiftStarPush) {.kind = SSP_EXACT,.empty = true};
	}
	if (overflow)
	{
		pfree(rows);
		return push;
	}
	qsort_arg(rows, n, sizeof(uint32), key_cmp, &key);
	push.kind = SSP_EXACT;
	push.rows = rows;
	push.nkeys = n;
	return push;
}

static SiftStarPush
push_of_column(const SiftStarDim *d, int k)
{
	return sift_star_push_hash_col(d, k, NULL, NULL, false);
}

bool
sift_star_dim_range(const SiftStarDim *dim, uint32 r, int64 *lo_out, int64 *hi_out)
{
	int64		lo = dim->rng_lo[r],
				hi = dim->rng_hi[r];

	if (!dim->shape.lo_inc)
	{
		if (lo == PG_INT64_MAX)
			return false;
		lo++;
	}
	if (!dim->shape.hi_inc)
	{
		if (hi == PG_INT64_MIN)
			return false;
		hi--;
	}
	*lo_out = lo;
	*hi_out = hi;
	return lo <= hi;
}

static SiftStarPush
period_push(const SiftStarDim *d)
{
	const SiftStarShape *sh = &d->shape;
	SiftStarRange *ranges;
	int			nr = 0;

	if (d->nrng == 0 || d->hull_min > d->hull_max)
		return (SiftStarPush) {.kind = SSP_NONE,.empty = true};
	/* check-memory: allow bounded by d->nrng, which fits d->shape.budget */
	ranges = palloc((Size) d->nrng * sizeof(SiftStarRange));
	for (uint32 i = 0; i < d->nrng; i++)
	{
		int64		lo,
					hi;

		if (!sift_star_dim_range(d, i, &lo, &hi))
			continue;
		if (nr == 0)
			ranges[nr++] = (SiftStarRange) {lo, hi};
		else if (lo <= ranges[nr - 1].hi || (ranges[nr - 1].hi < PG_INT64_MAX && lo == ranges[nr - 1].hi + 1))
			ranges[nr - 1].hi = Max(ranges[nr - 1].hi, hi);
		else
			ranges[nr++] = (SiftStarRange) {lo, hi};
	}
	if (nr == 0)
	{
		pfree(ranges);
		return (SiftStarPush) {.kind = SSP_NONE,.empty = true};
	}
	nr = sift_star_coalesce_ranges(ranges, nr, sift_star_range_list_max(sh->budget));
	if (nr == 1)
	{
		const int64 lo = ranges[0].lo,
					hi = ranges[0].hi;

		pfree(ranges);
		return (SiftStarPush) {.kind = SSP_RANGE,.lo = lo,.hi = hi};
	}
	return (SiftStarPush) {.kind = SSP_RANGE_LIST,.lo = ranges[0].lo,.hi = ranges[nr - 1].hi,.nranges = nr,.ranges = ranges};
}

SiftStarPush
sift_star_push(const SiftStarDim *d, int k)
{
	const SiftStarShape *sh = &d->shape;
	SiftStarPush push = {.kind = SSP_NONE};

	if (sift_star_keeps_fact(sh->mode) || sift_star_anti(sh->mode) || sh->nkeys <= k || (sift_star_period(sh->mode) && k > 0))
		return push;
	if (sift_star_period(sh->mode))
		return period_push(d);
	push.empty = d->ndistinct == 0;
	if (push.empty)
		push.kind = SSP_EXACT;
	else if (((sh->null_safe | sh->date_to_ts_mask | sh->dim_date_to_ts_mask) >> k) & 1)
		return push;
	else if (k == 0 && sh->kcls[0] == SSC_INT && (d->exact != NULL || d->dense))
	{
		push.kind = d->exact != NULL ? SSP_EXACT : SSP_RANGE;
		push.keys = d->exact;
		push.nkeys = d->nexact;
		push.lo = d->hull_min;
		push.hi = d->hull_max;
	}
	else if (sh->kcls[k] != SSC_F64 && !d->dense)
		push = push_of_column(d, k);
	return push;
}
