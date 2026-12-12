/*
 * bm25/merge/merge.c - the tiered merge policy shared by the hosts: segments of similar size merge together.
 */

#include "bm25/merge/merge.h"
#include "core/bounds.h"
#include "core/cmp.h"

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

/* Equal sizes keep directory order. Publication puts the output in the first replaced slot. */
static int
candidate_cmp(const void *a, const void *b)
{
	const SiftSegEntry *x = *(const SiftSegEntry *const *) a;
	const SiftSegEntry *y = *(const SiftSegEntry *const *) b;

	MERGE_WORK(comparisons++);
	return x->bytes == y->bytes ? SIFT_CMP3(x, y) : pg_cmp_u64(x->bytes, y->bytes);
}

static void
immutables(const SiftDirSnapshot *snap, const SiftMergePolicy *pol, SiftMergeQueue *q)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, immutables_visits, count));
	q->half = pol->max_merge_bytes ? pol->max_merge_bytes / 2 : PG_UINT64_MAX;
	q->order = palloc(Max(snap->nsegs, 1) * sizeof(*q->order));
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		q->count += e->bytes <= q->half;
		if (e->kind == SIFT_SEG_IMMUTABLE)
		{
			q->order[q->n++] = e;
			q->eligible += e->bytes <= q->half;
		}
	}
	MERGE_WORK(visits += snap->nsegs);
	MERGE_WORK(additions += q->n);
	MERGE_WORK(orderings++);
	qsort(q->order, q->n, sizeof(*q->order), candidate_cmp);
}

void
sift_merge_exclude(SiftMergeQueue *q, int i)
{
	int			pos = q->first + i;

	q->eligible -= pos < q->eligible;
	q->n--;
	memmove(q->order + pos, q->order + pos + 1, (q->n - pos) * sizeof(*q->order));
}

void
sift_merge_replace(SiftMergeQueue *q, SiftDirSnapshot *snap, int n, const SiftSegEntry *out)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, merge_replace_visits, count));
	const SiftSegEntry **first = q->order + q->first;
	const SiftSegEntry *slot = *first;

	for (int i = 0; i < n; i++)
	{
		slot = Min(slot, first[i]);
		q->count -= first[i]->bytes <= q->half;
		q->eligible -= first[i]->bytes <= q->half;
	}
	q->n -= n;
	memmove(first, first + n, (q->n - q->first) * sizeof(*first));
	MERGE_WORK(removals += n);
	if (out)
	{
		int			lo = 0,
					hi = q->n;

		snap->segs[slot - snap->segs] = *out;
		SIFT_BISECT(int, m, lo, hi, candidate_cmp(&q->order[m], &slot) < 0);
		memmove(q->order + lo + 1, q->order + lo, (q->n - lo) * sizeof(*first));
		q->order[lo] = slot;
		q->n++;
		q->count += out->bytes <= q->half;
		q->eligible += out->bytes <= q->half;
		MERGE_WORK(additions++);
	}
}

static int
pick_dead(Relation index, const SiftMergePolicy *pol, SiftMergeQueue *q, SiftSegEntry *sel)
{
	for (int i = 0; i < q->n; i++)
	{
		const SiftSegEntry *e = q->order[i];

		if (pol->mostly_dead ? pol->mostly_dead(index, e) : mostly_dead(index, e, pol->dead_pct ? pol->dead_pct : SIFT_MERGE_DEAD_PCT))
		{
			q->first = i;
			sel[0] = *e;
			return 1;
		}
	}
	return 0;
}

int
sift_merge_pick_dead(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, SiftSegEntry *sel)
{
	SiftMergeQueue q = {0};
	int			n;

	immutables(snap, pol, &q);
	n = pick_dead(index, pol, &q, sel);
	pfree(q.order);
	return n;
}

int
sift_merge_pick(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, bool force, SiftSegEntry *sel)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, merge_pick_visits, count));
	SiftMergeQueue local = {0};
	SiftMergeQueue *q = pol->queue ? pol->queue : &local;
	int			fanin = pol->fanin,
				picked = -1;

	if (!q->order)
		immutables(snap, pol, q);
	q->first = 0;
	if (force && q->eligible > 0)
		picked = q->eligible > 1 || (q->order[0]->flags & SIFT_SEG_DIRTY) ? q->eligible : pol->max_merge_bytes ? -1 : 0;
	for (int i = 0; picked < 0 && i + fanin <= q->eligible; i++)
		if (tier_of(q->order[i], pol) == tier_of(q->order[i + fanin - 1], pol))
		{
			q->first = i;
			picked = fanin;
			while (picked < 2 * fanin && i + picked < q->eligible && tier_of(q->order[i + picked], pol) == tier_of(q->order[i], pol))
				picked++;
		}
	if (picked < 0 && q->count > SIFT_MERGE_ENTRIES(fanin) && q->eligible >= 2)
		picked = Min(q->eligible, fanin);
	if (picked < 0)
		picked = pick_dead(index, pol, q, sel);
	else
		for (int i = 0; i < picked; i++)
			sel[i] = *q->order[q->first + i];
	if (!pol->queue)
		pfree(q->order);
	return picked;
}
