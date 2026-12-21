/*
 * core/f1/store/store_sbs.c - shared superblock range accounting for directory snapshots.
 */
#include "postgres.h"

#include "core/f1/store/store.h"

typedef struct SbEdge { uint64 sb; int delta; } SbEdge;

static int cmp_sb_edge(const void *a, const void *b)
{
	const SbEdge *x = a, *y = b;
	return (x->sb > y->sb) - (x->sb < y->sb);
}

uint64
sift_dir_shared_sbs(const SiftDirSnapshot *snap, SiftSbRange **ranges_out, int *nranges_out, uint64 *listed_out)
{
	SbEdge	   *edge = palloc((Size) Max(snap->nsegs, 1) * 2 * sizeof(SbEdge));
	SiftSbRange *out = ranges_out ? palloc((Size) Max(snap->nsegs, 1) * sizeof(SiftSbRange)) : NULL;
	int			ne = 0, nout = 0, cover = 0;
	uint64		shared = 0, listed = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
		{
			edge[ne++] = (SbEdge) {snap->segs[i].sb_lo, 1};
			edge[ne++] = (SbEdge) {(uint64) snap->segs[i].sb_hi + 1, -1};
		}
	qsort(edge, ne, sizeof(SbEdge), cmp_sb_edge);
	for (int i = 0; i < ne;)
	{
		uint64		sb = edge[i].sb;
		int			before = cover;

		for (; i < ne && edge[i].sb == sb; i++)
			cover += edge[i].delta;
		if (out && before < 2 && cover >= 2)
			out[nout++].lo = (uint32) sb;
		else if (out && before >= 2 && cover < 2)
			out[nout - 1].hi = (uint32) (sb - 1);
		if (cover >= 2 && i < ne)
		{
			shared += edge[i].sb - sb;
			listed += (edge[i].sb - sb) * (uint64) cover;
		}
	}
	pfree(edge);
	if (ranges_out) *ranges_out = out;
	if (nranges_out) *nranges_out = nout;
	if (listed_out) *listed_out = listed;
	return shared;
}
