#ifndef SIFT_F2_TID_INTERVAL_H
#define SIFT_F2_TID_INTERVAL_H

#include "col/f2/cache.h"
#include "core/bounds.h"
#include "core/steps.h"
#include "col/f2/gbuf/int.h"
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

typedef struct GranSlot
{
	uint64		tid_min;
	uint64		tid_max;
	uint32		gid;
} GranSlot;

typedef struct SiftGranIntervalIdx
{
	int			n;
	GranSlot   *slots;			/* ascending by tid_min */
	IntervalTree tree;
} SiftGranIntervalIdx;

typedef struct GranHits
{
	const SiftGranIntervalIdx *ix;
	uint32	   *gids;
	int			n;
} GranHits;

static int
gran_slot_cmp(const void *a, const void *b)
{
	const GranSlot *x = a,
			   *y = b;

	return x->tid_min != y->tid_min ? (x->tid_min > y->tid_min) - (x->tid_min < y->tid_min) : (x->gid > y->gid) - (x->gid < y->gid);
}

static bool
gran_hit(int i, void *arg)
{
	GranHits   *h = arg;
	h->gids[h->n++] = h->ix->slots[i].gid;
	return false;
}

static int
gid_cmp(const void *a, const void *b)
{
	uint32		x = *(const uint32 *) a,
				y = *(const uint32 *) b;

	return (x > y) - (x < y);
}

/* The envelope of the addresses of a part (SiftPartDesc.tid_min, tid_max) */
typedef struct TidSlot
{
	uint64		tid_min;
	uint64		tid_max;
	int32		partition;
	int32		part;
} TidSlot;

static int
slot_cmp(const void *a, const void *b)
{
	const TidSlot *x = a,
			   *y = b;

	return x->tid_min != y->tid_min ? (x->tid_min > y->tid_min) - (x->tid_min < y->tid_min) : (x->tid_max > y->tid_max) - (x->tid_max < y->tid_max);
}

typedef struct SlabEnv
{
	BlockNumber head;
	BlockNumber l0_head;
	uint64		appends;
	SiftChainStamp stamp;
	uint64		tid_min;
	uint64		tid_max;
	bool		l0_known;
	bool		known;
} SlabEnv;

typedef struct TidPartition
{
	uint64		id;
	uint64		gen;
} TidPartition;

/* The interval tree depends on the ordered part lists. A change to scopes alone preserves every slot. */
typedef struct TidIndex
{
	RelFileLocator locator;		/* first: the hash key */
	Oid			relid;
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the index is made */
	uint64		manifest_version;
	uint64		tick;			/* sift_cache_tick() of its last use */
	Size		bytes;
	int			visits;			/* the lookups that walk it now: it is neither evicted nor rebuilt under them */
	MemoryContext cx;			/* what the index holds */
	int			n;
	TidSlot    *slots;			/* the parts with an envelope, ascending by tid_min */
	IntervalTree tree;
	int			nloose;
	TidSlot    *loose;			/* the parts without one: every address may be in them */
	int			npartitions;
	TidPartition *partitions;
	SlabEnv    *slabs;			/* [v->npartitions] cached TID envelopes of un-flushed slabs, lazily filled */
	dlist_node	queue;
	dlist_node	lru_node;		/* in tid_lru, the one used longest ago first */
	dlist_node	rel_node;		/* in the list of its relation */
} TidIndex;

static bool
tid_index_matches(const TidIndex *ix, const SiftPlanSnapshot *v)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, tid_index_matches_visits, count));
	if (ix->manifest_version == UINT64_MAX || ix->npartitions != v->npartitions)
		return false;
	for (int i = 0; i < v->npartitions; i++)
		if (ix->partitions[i].id != v->partitions[i].part_id || ix->partitions[i].gen != v->partitions[i].manifest_gen)
			return false;
	return true;
}

typedef bool (*TidSlotVisit) (const TidSlot *slot, void *arg);

typedef struct SlotWalk
{
	const TidIndex *ix;
	TidSlotVisit visit;
	void	   *arg;
} SlotWalk;

static bool
slot_hit(int i, void *arg)
{
	SlotWalk   *w = arg;
	return w->visit(&w->ix->slots[i], w->arg);
}

/* Calls visit for the parts that may hold an address of [lo, hi], the latest by tid_min first: by the envelope of each, in O(log parts + the parts that overlap), and the parts without an envelope; visit returns true to stop */
static bool
tid_index_visit(const TidIndex *ix, uint64 lo, uint64 hi, TidSlotVisit visit, void *arg)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, tid_index_visit_visits, count));
	int			first = 0,
				last = ix->n;
	SlotWalk	w = {ix, visit, arg};
	SIFT_LINEAR_WALK(loose, ix->nloose);

	while (first < last)
	{
		int			mid = first + (last - first) / 2;

		if (ix->slots[mid].tid_min <= hi)
			first = mid + 1;
		else
			last = mid;
	}
	if (tree_walk(&ix->tree, first, lo, slot_hit, &w))
		return true;
	for (int k = 0; k < ix->nloose; k++)
	{
		SIFT_WALK_STEP(loose);
		if (visit(&ix->loose[k], arg))
			return true;
	}
	return false;
}

#define SIFT_LOCATE_ATTEMPTS(attempt) SIFT_RETRY_LOOP(attempt, Min(2, SIFT_RETRY_TRIES))

typedef struct LocateArg
{
	Relation	rel;
	uint64		tid;
	SiftF2Loc  *loc;
	bool		live_only;
	struct SiftXidCache *xc;
	SiftF2RowAccept accept;
	void	   *arg;
	SiftF2LocateRemap remap;
	SiftF2RowCheck check;
	struct SiftF2PackedTry *packed;
	bool		published;
	const struct SiftF2KeyRange *range;
#ifdef SIFT_TESTING
	int			requests;
	int			granules;
#endif
} LocateArg;

#ifdef SIFT_TESTING
#include "executor/instrument.h"
#include "pgstat.h"

static uint64 locate_sleeps;
static uint64 locate_parts;
#define pg_usleep(us) do { locate_sleeps++; pg_usleep(us); } while (0)

typedef struct LocateUsage
{
	BufferUsage buffers;
	int64		blocks;
	uint64		wal;
	uint64		sleeps;
	uint64		parts;
} LocateUsage;

static LocateUsage
locate_usage(Relation rel)
{
	int64		blocks = pgstat_should_count_relation(rel) ? rel->pgstat_info->counts.blocks_fetched : -1;

	return (LocateUsage) {pgBufferUsage, blocks, pgWalUsage.wal_bytes, locate_sleeps, locate_parts};
}

static void
locate_report(Relation rel, const LocateUsage *before, bool found, int requests, int granules)
{
	BufferUsage io = {0};
	int64		blocks = before->blocks >= 0 ? rel->pgstat_info->counts.blocks_fetched - before->blocks : -1;

	BufferUsageAccumDiff(&io, &pgBufferUsage, &before->buffers);
	elog(DEBUG1, "sift locate work: attempts=%d retries=%d parts=" UINT64_FORMAT, requests, requests - 1, locate_parts - before->parts);
	elog(DEBUG1, "sift locate: found=%d tid_requests=%d granules=%d blocks=" INT64_FORMAT " sleeps=" UINT64_FORMAT " hits=" INT64_FORMAT " reads=" INT64_FORMAT
		 " dirtied=" INT64_FORMAT " written=" INT64_FORMAT " temp_read=" INT64_FORMAT " temp_written=" INT64_FORMAT " wal=" UINT64_FORMAT,
		 found, requests, granules, blocks, locate_sleeps - before->sleeps, io.shared_blks_hit, io.shared_blks_read, io.shared_blks_dirtied, io.shared_blks_written,
		 io.temp_blks_read * BLCKSZ, io.temp_blks_written * BLCKSZ, pgWalUsage.wal_bytes - before->wal);
}

#endif

#endif
