/*
 * col/f2/slab_view.c - the micro-slabs of a partition as parts in memory, for a standby (f2_slab_view.h).
 *
 * check-memory: allow-allocs the rows of one slab (at most SIFT_L0_SLAB_FLUSH_ROWS) and the partitions of one manifest
 */
#include "postgres.h"

#include "access/xlog.h"
#include "lib/ilist.h"
#include "utils/snapmgr.h"

#include "col/f2/slab_view.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/gate.h"
#include "core/memtrack.h"
#include "core/xid_cache.h"

#define SLAB_REREAD_GATE	21	/* testing: a process reads again a slab of a view that it did not keep the rows of (the gates of core/f2/gate.h are 2 to 17, col/f2/uniq/shm.c has 20) */

/*
 * The rows a view read of each slab, kept while the view is: a part this backend makes again from the descriptor is made from them. A process that did not list the view reads the slab
 * again, which its writers append to meanwhile (a directory of hot shards is read shard by shard and newest page first): a primary lists a slab for a parallel scan only when its flush
 * does not land, and a standby always does; on a standby both reads keep the rows the snapshot of the statement sees, the same rows (seen_rows)
 */
typedef struct SlabRows
{
	dlist_node	node;
	RelFileLocator locator;
	uint64		part_id;
	BlockNumber head;
	SiftRowBuf *rb;
} SlabRows;

static dlist_head views_rows = DLIST_STATIC_INIT(views_rows);

static void
forget_rows(void *arg)
{
	dlist_delete(&((SlabRows *) arg)->node);
}

static void
keep_rows(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, MemoryContext mcxt)
{
	SlabRows   *k = MemoryContextAlloc(mcxt, sizeof(SlabRows));
	MemoryContextCallback *cb = MemoryContextAlloc(mcxt, sizeof(MemoryContextCallback));

	*k = (SlabRows) {.locator = rel->rd_locator,.part_id = part_id,.head = head,.rb = rb};
	*cb = (MemoryContextCallback) {forget_rows, k, NULL};
	MemoryContextRegisterResetCallback(mcxt, cb);
	dlist_push_head(&views_rows, &k->node);
}

/* The rows a view of this backend kept of the slab of the descriptor: the newest view first */
static const SiftRowBuf *
kept_rows(Relation rel, const SiftPartDesc *d, uint64 part_id)
{
	dlist_iter	it;

	dlist_foreach(it, &views_rows)
	{
		SlabRows   *k = dlist_container(SlabRows, node, it.cur);

		if (RelFileLocatorEquals(k->locator, rel->rd_locator) && k->part_id == part_id && k->head == d->header_blk && (uint64) k->rb->n == d->nrows)
			return k->rb;
	}
	return NULL;
}

static Snapshot
statement_snapshot(void)
{
	return ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
}

/* The rows of rb that keep(rb, r, arg) takes, in the order they were added */
static SiftRowBuf *
copy_rows(const SiftRowBuf *rb, const SiftPartSpec *spec, bool (*keep) (const SiftRowBuf *rb, int r, void *arg), void *arg)
{
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *copy = sift_rowbuf_new(spec);

	for (int r = 0; r < rb->n; r++)
		if (keep == NULL || keep(rb, r, arg))
			sift_rowbuf_copy_row(copy, rb, r, rb->xmin[r], rb->cmin[r], rb->subxid[r]);
	return copy;
}

static bool
row_seen(const SiftRowBuf *rb, int r, void *arg)
{
	return sift_vis_inserted_cached(arg, rb->xmin[r], rb->cmin[r]);
}

/*
 * The rows of rb the snapshot sees. Replay appends to a slab only the rows of transactions a snapshot of the standby does not see (a transaction's rows come before its commit), so every
 * process of a scan that reads the slab under its snapshot keeps the same rows, which the sort of a part puts in one order
 */
static SiftRowBuf *
seen_rows(SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap)
{
	SiftXidCache xc;
	SiftRowBuf *seen;

	sift_xid_cache_init(&xc, snap);
	seen = copy_rows(rb, spec, row_seen, &xc);
	sift_rowbuf_free(rb);
	return seen;
}

/* The rows of the slab at head, those the snapshot sees on a standby; limit >= 0: as many as the leader of a scan listed, or the slab changed under the statement */
static SiftRowBuf *
slab_rows(Relation rel, const SiftPartSpec *spec, uint64 part_id, BlockNumber head, int limit, uint64 tid)
{
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(spec);
	Snapshot	snap = statement_snapshot();

	sift_l0_slab_read_tid(rel, part_id, head, rb, spec, snap, tid);
	if (tid == 0 && RecoveryInProgress())
		rb = seen_rows(rb, spec, snap);
	if (limit >= 0 && rb->n != limit)
		ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("the micro-slab of partition %llu of \"%s\" changed while the statement read it", (unsigned long long) part_id,
																		   RelationGetRelationName(rel)),
						errhint("Run the statement again.")));
	return rb;
}

/* The part of the rows, which it sorts, or NULL when there is none */
static SiftPart *
rows_part(Relation rel, const SiftPartSpec *spec, uint64 part_id, SiftRowBuf *rb, SiftPartDesc *d)
{
	SiftColIn  *cols;
	SiftRows	r;

	if (rb->n == 0)
		return NULL;
	cols = palloc(Max(spec->ncols, 1) * sizeof(SiftColIn));
	sift_rowbuf_sort(rb, spec);
	sift_rowbuf_cluster(rb, spec, SIFT_TIER_HOT_L0);
	r = sift_rowbuf_rows(rb, cols, spec);
	return sift_part_rows_in_memory(rel, (uint32) part_id, SIFT_TIER_HOT_L0, &r, d);
}

SiftPart *
sift_f2_slab_part(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	const SiftRowBuf *kept = kept_rows(rel, d, part_id);
	SiftRowBuf *rb;
	SiftPartDesc made;
	SiftPart   *part;

	if (kept == NULL)
		SIFT_F2_GATE(SLAB_REREAD_GATE);
	rb = kept != NULL ? copy_rows(kept, &store->spec, NULL, NULL) : slab_rows(rel, &store->spec, part_id, d->header_blk, (int) d->nrows, 0);
	part = rows_part(rel, &store->spec, part_id, rb, &made);

	if (part == NULL)
		ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("the micro-slab of partition %u of \"%s\" is gone", part_id, RelationGetRelationName(rel)),
						errhint("Run the statement again.")));
	return part;
}

/* The descriptor the part of the slab of e has, or false when the statement sees no row in it; the rows are kept in mcxt for the parts made again from it */
static bool
sift_f2_slab_desc_read(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber l0_head, SiftPartDesc *d, MemoryContext mcxt, uint64 tid)
{
	MemoryContext caller = MemoryContextSwitchTo(mcxt);
	SiftRowBuf *rb = slab_rows(rel, &store->spec, e->part_id, l0_head, -1, tid);
	MemoryContext scratch;
	int			row = 0;

	while (tid != 0 && row < rb->n && rb->tid[row] != tid)
		row++;
	if (row == rb->n)
	{
		MemoryContextSwitchTo(caller);
		sift_rowbuf_free(rb);
		return false;
	}
	scratch = sift_mem_allocset_create(caller, "sift f2 slab view");
	MemoryContextSwitchTo(scratch);
	(void) rows_part(rel, &store->spec, e->part_id, copy_rows(rb, &store->spec, NULL, NULL), d);
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(scratch);
	keep_rows(rel, e->part_id, l0_head, rb, mcxt);
	d->header_blk = l0_head;
	d->ext_flags |= SIFT_PART_EXT_SLAB;
	return true;
}

bool
sift_f2_slab_locate_tid(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber l0_head, uint64 tid, SiftF2Loc *loc)
{
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(&store->spec);
	int			r = 0;

	Assert(tid != 0);
	if (l0_head == InvalidBlockNumber)
	{
		sift_rowbuf_free(rb);
		return false;
	}
	sift_l0_slab_read_tid(rel, e->part_id, l0_head, rb, &store->spec, statement_snapshot(), tid);
	while (r < rb->n && rb->tid[r] != tid)
		r++;
	if (r == rb->n)
	{
		sift_rowbuf_free(rb);
		return false;
	}
	loc->entry = *e;
	loc->gb = sift_f2_gbuf_single_row(rel, e, l0_head, rb, r);
	loc->row = 0;
	sift_rowbuf_free(rb);
	return true;
}

const SiftPlanSnapshot *
sift_f2_slab_view(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *snap, MemoryContext mcxt)
{
	SiftPlanSnapshot *view = NULL;

	if (snap->tails == NULL)
		snap = sift_plan_hydrated_get(rel, mcxt);
	for (int i = 0; i < snap->npartitions; i++)
	{
		SiftPartDesc d;
		SiftPlanPartList *list;
		SiftPartDesc *parts;
		BlockNumber l0_head = snap->tails[i].l0_head;

		if (l0_head == InvalidBlockNumber || !sift_f2_slab_desc_read(rel, store, &snap->partitions[i], l0_head, &d, mcxt, 0))
			continue;
		if (view == NULL)
		{
			view = MemoryContextAlloc(mcxt, sizeof(SiftPlanSnapshot));
			*view = *snap;
			view->partlists = MemoryContextAlloc(mcxt, Max(snap->npartitions, 1) * sizeof(SiftPlanPartList));
			memcpy(view->partlists, snap->partlists, snap->npartitions * sizeof(SiftPlanPartList));
			view->slabs_in_memory = true;
		}
		list = &view->partlists[i];
		parts = MemoryContextAlloc(mcxt, (list->nparts + 1) * sizeof(SiftPartDesc));
		for (int p = 0; p < list->nparts; p++)
			parts[p] = list->parts[p];
		parts[list->nparts] = d;
		list->parts = parts;
		list->nparts++;
	}
	return view != NULL ? view : snap;
}

const SiftPlanSnapshot *
sift_f2_view_matching(Relation rel, SiftF2Store *store, SiftPlanPartMatch match, void *arg, MemoryContext mcxt)
{
	MemoryContext caller;
	const SiftPlanSnapshot *snap;

	if (sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	caller = MemoryContextSwitchTo(mcxt);
	snap = sift_f2_slab_view(rel, store, sift_plan_hydrated_get_matching(rel, mcxt, match, arg), mcxt);
	MemoryContextSwitchTo(caller);
	return snap;
}

const SiftPlanSnapshot *sift_f2_view(Relation rel, SiftF2Store *store, MemoryContext mcxt) { return sift_f2_view_matching(rel, store, NULL, NULL, mcxt); }

const SiftPlanSnapshot *
sift_f2_parallel_view(Relation rel, SiftF2Store *store, MemoryContext mcxt)
{
	const SiftPlanSnapshot *snap;
	bool		saw_slab = false;
	bool		unflushed = false;

	if (RecoveryInProgress())
		return sift_f2_view(rel, store, mcxt);
	if (sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	snap = sift_plan_hydrated_get(rel, mcxt);
	for (int i = 0; i < snap->npartitions; i++)
		if (snap->tails[i].l0_head != InvalidBlockNumber)
		{
			saw_slab = true;
			/* A flush that does not land (lock held, chain moved, step spent) still holds those rows. */
			if (!sift_l0_slab_flush(rel, snap->partitions[i].part_id, snap->partitions[i].key_lo, &store->spec))
				unflushed = true;
		}
	if (unflushed)
		return sift_f2_slab_view(rel, store, sift_plan_hydrated_get(rel, mcxt), mcxt);
	return saw_slab ? sift_plan_hydrated_get(rel, mcxt) : snap;
}
