/*
 * bm25/merge/merge.c - the tiered merge policy shared by the hosts: segments of similar size merge together.
 */

#include "bm25/merge/merge.h"
#include "core/bounds.h"
#include "core/cmp.h"

int
sift_merge_tier(uint64 bytes, uint64 floor_bytes, int fanin)
{
	uint64		r = bytes / Max(floor_bytes, 1);
	uint64		f = (uint64) Max(fanin, 2);
	int			t = 0;

	for (; r >= f; r /= f)
		t++;
	return t;
}

static int
tier_of(const SiftSegEntry *s, const SiftMergePolicy *pol)
{
	return sift_merge_tier(s->bytes, pol->tier_base, pol->fanin);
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
update_reducible(SiftMergeQueue *q)
{
	if (q->n < 2)
	{
		q->eligible = 0;
		q->irreducible = 0;
		return;
	}
	if (q->order[0]->bytes > q->cap || q->order[1]->bytes > q->cap - q->order[0]->bytes)
	{
		q->eligible = 0;
		q->irreducible = q->n;
		return;
	}
	if (q->cap == PG_UINT64_MAX)
	{
		q->eligible = q->n;
		q->irreducible = 0;
		return;
	}
	{
		uint64		limit = q->cap - q->order[0]->bytes;
		int			lo = 2,
					hi = q->n;

		SIFT_BISECT(int, m, lo, hi, q->order[m]->bytes <= limit);
		q->eligible = lo;
		q->irreducible = q->n - lo;
	}
}

static int
window_fit(const SiftMergeQueue *q, int start, int max_n)
{
	uint64		sum = 0;
	int			k = 0;

	for (; k < max_n && start + k < q->n && q->order[start + k]->bytes <= q->cap - sum; k++)
		sum += q->order[start + k]->bytes;
	return k;
}

int
sift_merge_irreducible(const SiftDirSnapshot *snap, uint64 max_merge_bytes)
{
	uint64		min0 = PG_UINT64_MAX,
				min1 = PG_UINT64_MAX;
	int			nimm = 0,
				irred = 0;

	if (max_merge_bytes == 0)
		return 0;
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		if (e->kind != SIFT_SEG_IMMUTABLE)
			continue;
		nimm++;
		if (e->bytes <= min0)
		{
			min1 = min0;
			min0 = e->bytes;
		}
		else if (e->bytes < min1)
			min1 = e->bytes;
	}
	if (nimm < 2)
		return 0;
	if (min0 > max_merge_bytes || min1 > max_merge_bytes - min0)
		return nimm;
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE && e->bytes > max_merge_bytes - min0)
			irred++;
	}
	return irred;
}

static void
immutables(const SiftDirSnapshot *snap, const SiftMergePolicy *pol, SiftMergeQueue *q)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, immutables_visits, count));
	q->cap = pol->max_merge_bytes ? pol->max_merge_bytes : PG_UINT64_MAX;
	q->count = snap->nsegs;
	q->order = palloc(Max(snap->nsegs, 1) * sizeof(*q->order));
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE)
			q->order[q->n++] = e;
	}
	MERGE_WORK(visits += snap->nsegs);
	MERGE_WORK(additions += q->n);
	MERGE_WORK(orderings++);
	qsort(q->order, q->n, sizeof(*q->order), candidate_cmp);
	update_reducible(q);
}

void
sift_merge_exclude(SiftMergeQueue *q, int i)
{
	int			pos = q->first + i;

	q->n--;
	memmove(q->order + pos, q->order + pos + 1, (q->n - pos) * sizeof(*q->order));
	update_reducible(q);
}

void
sift_merge_replace(SiftMergeQueue *q, SiftDirSnapshot *snap, int n, const SiftSegEntry *out)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, merge_replace_visits, count));
	const SiftSegEntry **first = q->order + q->first;
	const SiftSegEntry *slot = *first;

	for (int i = 0; i < n; i++)
		slot = Min(slot, first[i]);
	q->count -= n;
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
		q->count++;
		MERGE_WORK(additions++);
	}
	update_reducible(q);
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

static inline bool
same_subtier(const SiftSegEntry *hi, const SiftSegEntry *lo, int fanin)
{
	return sift_merge_tier(hi->bytes, lo->bytes, fanin) == 0 &&
		sift_merge_tier(hi->ndocs, lo->ndocs, fanin) == 0;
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
	if (force && q->n > 0)
	{
		if (q->eligible >= 2)
			picked = q->eligible;
		else if (q->n == 1 && (q->order[0]->flags & SIFT_SEG_DIRTY))
			picked = 1;
		else
			picked = pol->max_merge_bytes ? -1 : 0;
	}
	for (int i = 0; picked < 0 && i + fanin <= q->eligible; i++)
	{
		int			t = tier_of(q->order[i], pol);

		const bool	sub_base = pol->subtier_ratio && t == 0 &&
			q->order[i + fanin - 1]->bytes < pol->tier_base;

		if (tier_of(q->order[i + fanin - 1], pol) == t &&
			(!sub_base || same_subtier(q->order[i + fanin - 1], q->order[i], fanin)) &&
			q->order[i]->bytes <= q->cap && q->order[i + 1]->bytes <= q->cap - q->order[i]->bytes)
		{
			int			same = fanin;

			while (same < 2 * fanin && i + same < q->eligible &&
				   tier_of(q->order[i + same], pol) == t &&
				   (!sub_base ||
					(q->order[i + same]->bytes < pol->tier_base
					 ? same_subtier(q->order[i + same], q->order[i], fanin)
					 : sift_merge_tier(q->order[i + same]->bytes, q->order[i]->bytes, fanin) <= 1)))
				same++;
			q->first = i;
			picked = pol->max_merge_bytes ? window_fit(q, i, same) : same;
		}
	}
	if (picked < 0 && q->count > SIFT_MERGE_ENTRIES(fanin) && q->eligible >= 2)
	{
		int			max_n = Min(q->eligible, fanin);

		q->first = 0;
		picked = pol->max_merge_bytes ? window_fit(q, 0, max_n) : max_n;
	}
	if (picked < 0)
		picked = pick_dead(index, pol, q, sel);
	else
		for (int i = 0; i < picked; i++)
			sel[i] = *q->order[q->first + i];
	if (!pol->queue)
		pfree(q->order);
	return picked;
}
