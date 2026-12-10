#ifndef SIFT_F2_TID_INTERVAL_H
#define SIFT_F2_TID_INTERVAL_H

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

/*
 * Intervals [min, max] kept sorted by min with the greatest max of each subtree in a complete binary tree over them (leaf i is node leaves + i, a node holds the greater of its two): the
 * intervals that meet [lo, hi] are those of the first `first` ones (min <= hi) whose subtree holds a max of lo or more, found by a walk that leaves every other subtree unvisited, whatever
 * the intervals before are (one that spans every address does not make the walk linear).
 */
typedef struct IntervalTree
{
	uint32		leaves;			/* a power of two, at least n */
	uint64	   *max;			/* [2 * leaves] */
} IntervalTree;

static IntervalTree
tree_build(MemoryContext cx, const uint64 *maxes, int n)
{
	IntervalTree t = {.leaves = pg_nextpower2_32(Max(n, 1))};

	t.max = MemoryContextAllocZero(cx, 2 * (size_t) t.leaves * sizeof(uint64));
	for (int i = 0; i < n; i++)
		t.max[t.leaves + i] = maxes[i];
	for (uint32 v = t.leaves - 1; v >= 1; v--)
		t.max[v] = Max(t.max[2 * v], t.max[2 * v + 1]);
	return t;
}

typedef struct TreeWalk
{
	uint32		node;
	uint32		from;
	uint32		to;
} TreeWalk;

/* Calls hit(i, arg) for the intervals i < first whose max is lo or more, the last first; hit returns true to stop; true when it did */
static bool
tree_walk(const IntervalTree *t, int first, uint64 lo, bool (*hit) (int i, void *arg), void *arg)
{
	TreeWalk	stack[64];
	int			sp = 0;

	if (first <= 0 || t->max[1] < lo)
		return false;
	stack[sp++] = (TreeWalk) {1, 0, t->leaves};
	while (sp > 0)
	{
		TreeWalk	w = stack[--sp];
		uint32		mid = (w.from + w.to) / 2;

		if ((int) w.from >= first || t->max[w.node] < lo)
			continue;
		if (w.node >= t->leaves)
		{
			if (hit((int) (w.node - t->leaves), arg))
				return true;
			continue;
		}
		stack[sp++] = (TreeWalk) {2 * w.node, w.from, mid};
		stack[sp++] = (TreeWalk) {2 * w.node + 1, mid, w.to};
	}
	return false;
}

#endif
