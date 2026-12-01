/*
 * bm25/merge/merge.c - the tiered merge policy shared by the hosts: segments of similar size merge together.
 */

#include "bm25/merge/merge.h"

static int
tier_of(const SiftSegEntry *s, const SiftMergePolicy *pol)
{
	uint64		r = s->bytes / Max(pol->tier_base, 1);
	int			t = 0;

	for (; r >= (uint64) pol->fanin; r /= pol->fanin)
		t++;
	return t;
}

bool
sift_merge_same_tier(const SiftMergePolicy *pol, const SiftSegEntry *e, int n)
{
	for (int i = 1; i < n; i++)
		if (tier_of(&e[i], pol) != tier_of(&e[0], pol))
			return false;
	return true;
}

int
sift_seg_bytes_cmp(const void *a, const void *b)
{
	return pg_cmp_u64(((const SiftSegEntry *) a)->bytes, ((const SiftSegEntry *) b)->bytes);
}

/* A segment of which dead_pct percent or more of the documents were deleted */
static bool
mostly_dead(Relation index, const SiftSegEntry *e, int dead_pct)
{
	SiftSegment *seg;
	bool		dead;

	if (!(e->flags & SIFT_SEG_DIRTY))
		return false;
	seg = sift_seg_open(index, e, CurrentMemoryContext);
	dead = sift_seg_live_docs(seg) * 100 <= (uint64) e->ndocs * (100 - dead_pct);
	sift_seg_close(seg);
	return dead;
}

/* The immutable segments of snap, smallest first */
static int
immutables(const SiftDirSnapshot *snap, SiftSegEntry *imm)
{
	int			n = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
			imm[n++] = snap->segs[i];
	qsort(imm, n, sizeof(SiftSegEntry), sift_seg_bytes_cmp);
	return n;
}

static int
pick_dead(Relation index, const SiftMergePolicy *pol, const SiftSegEntry *imm, int n, SiftSegEntry *sel)
{
	for (int i = 0; i < n; i++)
		if (pol->mostly_dead ? pol->mostly_dead(index, &imm[i]) : mostly_dead(index, &imm[i], pol->dead_pct ? pol->dead_pct : SIFT_MERGE_DEAD_PCT))
		{
			sel[0] = imm[i];
			return 1;
		}
	return 0;
}

int
sift_merge_pick_dead(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, SiftSegEntry *sel)
{
	SiftSegEntry *imm = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	int			n = pick_dead(index, pol, imm, immutables(snap, imm), sel);

	pfree(imm);
	return n;
}

int
sift_merge_pick(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, bool force, SiftSegEntry *sel)
{
	SiftSegEntry *imm = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	uint64		half = pol->max_merge_bytes ? pol->max_merge_bytes / 2 : PG_UINT64_MAX;
	int			n = immutables(snap, imm),
				eligible = n,
				fanin = pol->fanin,
				picked = -1,
				count = snap->nsegs;

	while (eligible > 0 && imm[eligible - 1].bytes > half)
		eligible--;
	if (force && eligible > 0)
	{
		memcpy(sel, imm, eligible * sizeof(SiftSegEntry));
		picked = eligible > 1 || (imm[0].flags & SIFT_SEG_DIRTY) ? eligible : pol->max_merge_bytes ? -1 : 0;
	}
	for (int i = 0; picked < 0 && i + fanin <= eligible; i++)
		if (tier_of(&imm[i], pol) == tier_of(&imm[i + fanin - 1], pol))
		{
			picked = 0;
			for (int j = i; j < eligible && tier_of(&imm[j], pol) == tier_of(&imm[i], pol) && picked < 2 * fanin; j++)
				sel[picked++] = imm[j];
		}
	if (picked < 0 && pol->max_merge_bytes && count > SIFT_MERGE_ENTRIES(fanin))
		for (int i = 0; i < snap->nsegs; i++)
			count -= snap->segs[i].bytes > half;
	if (picked < 0 && count > SIFT_MERGE_ENTRIES(fanin) && eligible >= 2)
	{
		memcpy(sel, imm, Min(eligible, fanin) * sizeof(SiftSegEntry));
		picked = Min(eligible, fanin);
	}
	if (picked < 0)
		picked = pick_dead(index, pol, imm, n, sel);
	pfree(imm);
	return picked;
}
