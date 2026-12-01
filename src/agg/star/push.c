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

static SiftStarPush
push_of_column(const SiftStarDim *d, int k)
{
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	PushKey		key = {d, k};
	SiftStarPush push = {.kind = d->ndistinct <= SIFT_STAR_EXACT_MAX ? SSP_EXACT : is_int ? SSP_RANGE : SSP_NONE,
						.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};

	if (push.kind == SSP_NONE)
		return push;
	uint32	   *rows = push.kind == SSP_EXACT ? palloc(d->ndistinct * sizeof(uint32)) : NULL;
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
	SiftStarRange ranges[SIFT_STAR_RANGE_LIST_MAX];
	int			nr = 0;
	int64		env_lo = PG_INT64_MAX,
				env_hi = PG_INT64_MIN;
	bool		overflow = false;

	if (d->nrng == 0 || d->hull_min > d->hull_max)
		return (SiftStarPush) {.kind = SSP_NONE,.empty = true};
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
		env_lo = Min(env_lo, lo);
		env_hi = Max(env_hi, hi);
		if (overflow)
			continue;
		if (nr == 0)
			ranges[nr++] = (SiftStarRange) {lo, hi};
		else if (lo <= ranges[nr - 1].hi || (ranges[nr - 1].hi < PG_INT64_MAX && lo == ranges[nr - 1].hi + 1))
			ranges[nr - 1].hi = Max(ranges[nr - 1].hi, hi);
		else if (nr < SIFT_STAR_RANGE_LIST_MAX)
			ranges[nr++] = (SiftStarRange) {lo, hi};
		else
			overflow = true;
	}
	if (nr == 0)
		return (SiftStarPush) {.kind = SSP_NONE,.empty = true};
	if (overflow || nr == 1)
		return (SiftStarPush) {.kind = SSP_RANGE,.lo = env_lo,.hi = env_hi};
	{
		SiftStarPush push = {.kind = SSP_RANGE_LIST,.lo = ranges[0].lo,.hi = ranges[nr - 1].hi,.nranges = nr};

		memcpy(push.ranges, ranges, (size_t) nr * sizeof(SiftStarRange));
		return push;
	}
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
		push.kind = d->exact != NULL ? SSP_EXACT : SSP_RANGE;
		push.keys = d->exact;
		push.nkeys = push.kind == SSP_EXACT ? d->nexact : 0;
		push.lo = d->hull_min;
		push.hi = d->hull_max;
	}
	else if (sh->kcls[k] != SSC_F64 && !d->dense)
		push = push_of_column(d, k);
	return push;
}
