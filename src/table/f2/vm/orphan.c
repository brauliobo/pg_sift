#include "postgres.h"

#include "table/f2/vm/int.h"

/* TTL can remove every row of a vblock, leaving no span for the visibility-map pass to visit. */
void
sift_vm_orphan_gaps(VmOrphanSweep *sw, const Spans *clean, const Spans *unfit, uint64 limit)
{
	uint64		next = 0;
	int			c = 0, u = 0;
	/* check-memory: allow one gap per already budgeted span, plus the final gap */
	SiftVmClearRange *gaps = palloc(((Size) clean->n + unfit->n + 1) * sizeof(*gaps));

	while (next < limit && (c < clean->n || u < unfit->n))
	{
		const Span *s = (c < clean->n && (u == unfit->n || clean->v[c].lo <= unfit->v[u].lo)) ? &clean->v[c++] : &unfit->v[u++];

		if (s->lo >= limit)
			break;
		if (next < s->lo)
			gaps[sw->ngaps++] = (SiftVmClearRange) {next, s->lo - 1};
		next = s->hi >= limit ? limit : Max(next, s->hi + 1);
	}
	if (next < limit)
		gaps[sw->ngaps++] = (SiftVmClearRange) {next, limit - 1};
	sw->gaps = gaps;
}

static int
gap_cmp(const void *key, const void *entry)
{
	BlockNumber blk = *(const BlockNumber *) key;
	const SiftVmClearRange *gap = entry;

	return blk < gap->lo ? -1 : blk > gap->hi;
}

bool
sift_vm_orphan_gap(const VmOrphanSweep *sw, BlockNumber blk)
{
	return sw->ngaps > 0 && bsearch(&blk, sw->gaps, sw->ngaps, sizeof(*sw->gaps), gap_cmp) != NULL;
}
