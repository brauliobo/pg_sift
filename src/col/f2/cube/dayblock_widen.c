/*
 * col/f2/cube/dayblock_widen.c - day tables of a summary whose map measures grew: days added before the growth read the new
 * measures as all NULL. Portable (core/host.h only).
 */
/* check-memory: allow-allocs a widened day table replaces its measure array, bounded like the table it widens */
#include "core/host.h"

#include "col/f2/cube/dayblock_int.h"

/* The leaves from FROM on of a day of ROWS rows that had no such measures: all NULL */
void
sift_sday_null_leaves(const SiftScopeShape *s, SiftScopeLeafAgg *leaf, uint32 from, uint64 rows)
{
	for (uint32 m = from; m < s->nmeas; m++)
		leaf[m] = (SiftScopeLeafAgg) {.zflags = sift_scube_leaf_flags(s, m), .nnull = rows};
}

/* The table gains the measures its days were added without: all their rows NULL */
void
sift_sday_widen(SiftScopeDayTable *t, const SiftScopeShape *to)
{
	const uint32 from = t->shape.nmeas;
	const uint32 kept = (uint32) ((UINT64_C(1) << from) - 1);
	const uint32 grown = (uint32) ((UINT64_C(1) << to->nmeas) - (UINT64_C(1) << from));
	SiftScopeLeafAgg *meas = palloc((Size) t->cap * to->nmeas * sizeof(SiftScopeLeafAgg));

	t->shape.nmeas = to->nmeas;
	t->shape.float_meas = (t->shape.float_meas & kept) | (to->float_meas & grown);
	t->shape.bin_meas = (t->shape.bin_meas & kept) | (to->bin_meas & grown);
	for (uint32 i = 0; i < t->n; i++)
	{
		SiftScopeLeafAgg *leaf = meas + (Size) t->e[i].slot * to->nmeas;

		if (from > 0)
			memcpy(leaf, t->meas + (Size) t->e[i].slot * from, (Size) from * sizeof(*leaf));
		sift_sday_null_leaves(&t->shape, leaf, from, t->e[i].row_count);
	}
	if (t->meas != NULL)
		pfree(t->meas);
	t->meas = meas;
	t->bytes += (Size) t->cap * (to->nmeas - from) * sizeof(SiftScopeLeafAgg);
}
