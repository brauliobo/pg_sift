/*
 * agg/star/push.c - what the keys a dimension holds prove of the scan of the fact table (sift_star_push, agg/star/star.h).
 */
#include "core/host.h"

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
i64_cmp(const void *a, const void *b)
{
	const int64 x = *(const int64 *) a,
				y = *(const int64 *) b;

	return x < y ? -1 : x > y;
}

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
		return d->col[k][i] < d->col[k][j] ? -1 : d->col[k][i] > d->col[k][j];
	const uint32 ni = d->len[k][i],
				nj = d->len[k][j];

	return ni != nj ? (ni < nj ? -1 : 1) : ni == 0 ? 0 : memcmp(d->arena + d->col[k][i], d->arena + d->col[k][j], ni);
}

static int64 *
exact_int_keys(const SiftStarDim *d, uint32 *n_out)
{
	/* check-memory: allow bounded by sift_star_exact_max(d->shape.budget) <= 65536 */
	int64	   *keys = palloc((Size) Max(d->ndistinct, 1) * sizeof(int64));
	uint32		n = 0;

	if (d->dense)
	{
		const uint32 nwords = (d->dcap + 63) / 64;

		for (uint32 w = 0; w < nwords; w++)
		{
			uint64		bits = d->dhas[w];

			while (bits != 0)
			{
				const uint32 s = (w << 6) + (uint32) pg_rightmost_one_pos64(bits);

				bits &= bits - 1;
				if (s < d->dcap)
					keys[n++] = d->dbase + (int64) s;
			}
		}
		*n_out = n;
		return keys;
	}
	for (uint32 slot = 0; slot < d->ht_cap; slot++)
		if (d->head[slot] != 0)
			keys[n++] = (int64) d->col[0][d->head[slot] - 1];
	qsort(keys, n, sizeof(int64), i64_cmp);
	{
		uint32		m = 0;

		for (uint32 i = 0; i < n; i++)
			if (m == 0 || keys[i] != keys[m - 1])
				keys[m++] = keys[i];
		*n_out = m;
	}
	return keys;
}

static SiftStarPush
push_of_column(const SiftStarDim *d, int k)
{
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	const uint32 exact_max = sift_star_exact_max(d->shape.budget);
	PushKey		key = {d, k};
	SiftStarPush push = {.kind = d->ndistinct <= exact_max ? SSP_EXACT : is_int ? SSP_RANGE : SSP_NONE,
						.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};

	if (push.kind == SSP_NONE)
		return push;
	/* check-memory: allow bounded by sift_star_exact_max(d->shape.budget) <= 65536 */
	uint32	   *rows = push.kind == SSP_EXACT ? palloc((Size) d->ndistinct * sizeof(uint32)) : NULL;
	uint32		n = 0;

	for (uint32 slot = 0; slot < d->ht_cap; slot++)
	{
		if (d->head[slot] == 0)
			continue;
		const uint32 i = d->head[slot] - 1;

		if (is_int)
		{
			push.lo = Min(push.lo, (int64) d->col[k][i]);
			push.hi = Max(push.hi, (int64) d->col[k][i]);
		}
		if (rows != NULL)
			rows[n++] = i;
	}
	if (rows != NULL)
	{
		qsort_arg(rows, n, sizeof(uint32), key_cmp, &key);
		for (uint32 i = 0; i < n; i++)
			if (push.nkeys == 0 || key_cmp(&rows[push.nkeys - 1], &rows[i], &key) != 0)
				rows[push.nkeys++] = rows[i];
	}
	push.rows = rows;
	return push;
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
		int64		lo = d->rng_lo[i],
					hi = d->rng_hi[i];

		if (!sh->lo_inc)
		{
			if (lo == PG_INT64_MAX)
				continue;
			lo++;
		}
		if (!sh->hi_inc)
		{
			if (hi == PG_INT64_MIN)
				continue;
			hi--;
		}
		if (lo > hi)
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

	if (sift_star_keeps_fact(sh->mode) || sift_star_anti(sh->mode) || sh->nkeys <= k || (sift_star_period(sh->mode) && (sh->left || k > 0)))
		return push;
	if (sift_star_period(sh->mode))
		return period_push(d);
	push.empty = d->ndistinct == 0;
	if (push.empty)
		push.kind = SSP_EXACT;
	else if (k == 0 && sh->kcls[0] == SSC_INT)
	{
		const uint32 exact_max = sift_star_exact_max(sh->budget);

		if (d->exact != NULL && d->nexact <= exact_max)
		{
			push.kind = SSP_EXACT;
			push.keys = d->exact;
			push.nkeys = d->nexact;
		}
		else if (d->exact == NULL && d->ndistinct <= exact_max)
		{
			push.kind = SSP_EXACT;
			push.keys = exact_int_keys(d, &push.nkeys);
		}
		else
			push.kind = SSP_RANGE;
		push.lo = d->hull_min;
		push.hi = d->hull_max;
	}
	else if (sh->kcls[k] != SSC_F64 && !d->dense)
		push = push_of_column(d, k);
	return push;
}
