/*
 * agg/star/push.c - what the keys a dimension holds prove of the scan of the fact table (sift_star_push, agg/star/star.h).
 */
#include "core/host.h"

#include "agg/star/star.h"

static bool
row_has_null_key(const SiftStarDim *d, uint32 i)
{
	for (int k = 0; k < d->shape.nkeys; k++)
		if (d->null[k][i])
			return true;
	return false;
}

static bool
same_value(const SiftStarDim *d, int k, uint32 a, uint32 b)
{
	if (d->shape.kcls[k] != SSC_STR)
		return d->col[k][a] == d->col[k][b];
	return d->len[k][a] == d->len[k][b] && memcmp(d->arena + d->col[k][a], d->arena + d->col[k][b], d->len[k][a]) == 0;
}

/* The distinct values of key k (a row of each, while the table holds at most SIFT_STAR_EXACT_MAX rows) and the range of an integer key, read from the rows of a hash table */
static SiftStarPush
push_of_column(const SiftStarDim *d, int k)
{
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	SiftStarPush push = {.kind = d->nrows <= SIFT_STAR_EXACT_MAX ? SSP_EXACT : is_int ? SSP_RANGE : SSP_NONE,.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};
	uint32	   *rows = push.kind == SSP_EXACT ? palloc(SIFT_STAR_EXACT_MAX * sizeof(uint32)) : NULL;

	for (uint32 i = 0; push.kind != SSP_NONE && i < d->nrows; i++)
	{
		uint32		j = 0;

		if (row_has_null_key(d, i))
			continue;
		if (is_int)
		{
			push.lo = Min(push.lo, (int64) d->col[k][i]);
			push.hi = Max(push.hi, (int64) d->col[k][i]);
		}
		if (push.kind != SSP_EXACT)
			continue;
		while (j < push.nkeys && !same_value(d, k, rows[j], i))
			j++;
		if (j == push.nkeys)
			rows[push.nkeys++] = i;
	}
	push.rows = rows;
	return push;
}

SiftStarPush
sift_star_push(const SiftStarDim *d, int k)
{
	const SiftStarShape *sh = &d->shape;
	SiftStarPush push = {.kind = SSP_NONE};

	if (sift_star_keeps_fact(sh->mode) || sift_star_anti(sh->mode) || sh->nkeys <= k || (sift_star_period(sh->mode) && (sh->left || k > 0)))
		return push;
	if (sift_star_period(sh->mode))
	{
		push.empty = d->hull_min > d->hull_max;
		if (!push.empty)
			push = (SiftStarPush) {.kind = SSP_RANGE,.lo = d->hull_min,.hi = d->hull_max};
		return push;
	}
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
