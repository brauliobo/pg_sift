/*
 * agg/batch_source.c - what a storage format asks of the operators of Sift Aggregate while it makes the batches of a scan (agg/batch_source.h): to keep the program of the quals as long as
 * the source and to cover the zone of the timestamps of a batch before the program reads them.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/memutils.h"

#include "agg/vexpr.h"
#include "core/zoneoff.h"

SiftAggVexpr *
sift_agg_vexpr_dup(MemoryContext cx, const SiftAggVexpr *quals)
{
	SiftAggVexpr *copy = MemoryContextAlloc(cx, sizeof(SiftAggVexpr));

	*copy = *quals;
	return copy;
}

void
sift_agg_vexpr_cover(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b)
{
	int64		lo = INT64_MAX,
				hi = INT64_MIN;

	if (quals->zone == NULL)
		return;
	for (int i = 0; i < in->ncols; i++)
	{
		const SiftVec *v = &b->col[i];

		if (in->col[i].typid != TIMESTAMPTZOID && in->col[i].typid != TIMESTAMPOID)
			continue;
		for (int r = 0; r < b->n; r++)
			if ((v->valid[r >> 6] >> (r & 63)) & 1)
			{
				lo = Min(lo, ((const int64 *) v->data)[r]);
				hi = Max(hi, ((const int64 *) v->data)[r]);
			}
	}
	if (lo <= hi)
		zone_cover(quals->zone, lo, hi);
}
