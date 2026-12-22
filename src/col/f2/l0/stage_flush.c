/*
 * col/f2/l0/stage_flush.c - primitive 1: the rows and the deletes a transaction staged (col/f2/l0/stage.c) are written for the partitions they belong to.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "core/derived.h"
#include "col/granule/granule.h"

#include "access/relation.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"

#include "col/f2/agg/col_synopsis.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/batch.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/stage_int.h"
#include "col/f2/uniq/shm.h"
#include "col/pg.h"
#include "core/errctx.h"
#include "core/shm/dsmreg.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/catname.h"
#include "core/sift.h"

typedef struct UncommittedLayout
{
	RelFileLocator locator;
	SubTransactionId subid;
} UncommittedLayout;

static List *uncommitted_layouts = NIL;
static bool layout_cb_registered = false;

static void
layout_xact(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT)
		uncommitted_layouts = NIL;
}

static void
layout_subxact(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	foreach_ptr(UncommittedLayout, u, uncommitted_layouts)
	{
		if (event == SUBXACT_EVENT_ABORT_SUB && u->subid >= mySubid)
			uncommitted_layouts = foreach_delete_current(uncommitted_layouts, u);
		else if (event == SUBXACT_EVENT_COMMIT_SUB && u->subid == mySubid)
			u->subid = parentSubid;
	}
}

void
sift_stage_note_uncommitted_layout(Relation rel)
{
	SubTransactionId sub = GetCurrentSubTransactionId();
	MemoryContext old;
	UncommittedLayout *u;
	sift_xact_touch();
	if (!layout_cb_registered)
	{
		sift_xact_callback(layout_xact, NULL);
		sift_subxact_callback(layout_subxact, NULL);
		layout_cb_registered = true;
	}
	foreach_ptr(UncommittedLayout, cur, uncommitted_layouts)
		if (RelFileLocatorEquals(cur->locator, rel->rd_locator) && cur->subid == sub)
			return;
	old = MemoryContextSwitchTo(TopTransactionContext);
	u = palloc(sizeof(UncommittedLayout));
	*u = (UncommittedLayout) {.locator = rel->rd_locator,.subid = sub};
	uncommitted_layouts = lcons(u, uncommitted_layouts);
	MemoryContextSwitchTo(old);
}

static bool
layout_uncommitted(Relation rel)
{
	foreach_ptr(UncommittedLayout, u, uncommitted_layouts)
		if (RelFileLocatorEquals(u->locator, rel->rd_locator))
			return true;
	return false;
}

static int
del_cmp(const void *a, const void *b)
{
	const SiftStageDel *x = a,
			   *y = b;
	int			c = memcmp(x->key, y->key, SIFT_BOUND_BYTES);
	return c != 0 ? c : (x->tid > y->tid) - (x->tid < y->tid);
}

/* Deletes of the transaction in the order of their keys: a copy for a flush while the transaction runs (one that fails leaves the stage, its order and its index as they were), the stage's own at its end */
typedef struct DelSet
{
	SiftStageDel *v;
	int			n;
} DelSet;

typedef struct DelRun
{
	int			from;
	int			to;
	int			nupdates;
	bool		done;
} DelRun;

/* The records of a run: one for a delete, the adjacent pair of the old address and its successor for an update (nrecs of them); the top xid ends them at the commit, each its own while the transaction runs.
 * A withdrawn speculative insertion keeps FrozenTransactionId: it was never there for any snapshot */
static SiftPendDelRec *
run_recs(const SiftStageDel *dels, const DelRun *r, int *nrecs, bool at_end)
{
	SiftPendDelRec *recs = palloc((r->to - r->from + r->nupdates) * sizeof(SiftPendDelRec));
	TransactionId top = at_end ? GetTopTransactionId() : InvalidTransactionId;
	int			n = 0;
	for (int i = r->from; i < r->to; i++)
	{
		const SiftStageDel *d = &dels[i];
		recs[n++] = (SiftPendDelRec) {.tid = d->tid | (d->is_update ? SIFT_PD_TID_UPDATED : 0),.xmax = at_end && TransactionIdIsNormal(d->xmax) ? top : d->xmax,.cmax = d->cmax};
		if (d->is_update)
			recs[n++] = (SiftPendDelRec) {.tid = d->succ_tid | SIFT_PD_TID_SUCC,.xmax = InvalidTransactionId,.cmax = 0};
	}
	*nrecs = n;
	return recs;
}

static DelRun
delete_run(DelSet ds, int from, const uint8 *lo, const uint8 *hi)
{
	DelRun		run = {.from = from,.to = from};

	sift_phase_visit(sift_resource_id(col_stage_flush, delete_run_visits, count));
	while (run.to < ds.n && sift_manifest_contains(lo, hi, ds.v[run.to].key))
		run.nupdates += ds.v[run.to++].is_update;
	return run;
}

static void
sort_deletes(DelSet ds)
{
	int			ordered;

	for (ordered = 1; ordered < ds.n && del_cmp(&ds.v[ordered - 1], &ds.v[ordered]) < 0; ordered++)
		;
	if (ordered < ds.n)
		qsort(ds.v, ds.n, sizeof(SiftStageDel), del_cmp);
}

static DelSet
sorted_deletes(const SiftTxnStage *st, bool at_end)
{
	DelSet		ds = {.v = st->dels,.n = st->ndels};

	if (!at_end)
		ds.v = memcpy(palloc(ds.n * sizeof(*ds.v)), st->dels, ds.n * sizeof(*ds.v));
	sort_deletes(ds);
	return ds;
}

static void
write_deletes(Relation rel, SiftTxnStage *st, bool at_end)
{
	DelSet		ds = sorted_deletes(st, at_end);

	sift_phase_visit(sift_resource_id(col_stage_flush, write_deletes_visits, count));
	for (int i = 0; i < ds.n;)
	{
		const uint8 *key = ds.v[i].key;
		const SiftPartitionEntry *route = sift_manifest_route(rel, &st->routing, key);
		SiftPartitionEntry e;
		DelRun		run;
		int			nrecs;
		SiftPendDelRec *recs;
		BlockNumber blocked_slab;

		run = delete_run(ds, i, route->key_lo, route->key_hi);
		nrecs = run.to - run.from + run.nupdates;
		if (nrecs >= SIFT_BULK_DEL_MIN)
		{
			recs = run_recs(ds.v, &run, &nrecs, at_end);
			if (sift_del_route_range(rel, route->part_id, route->key_lo, route->key_hi, recs, nrecs, &st->spec))
			{
				pfree(recs);
				sift_route_stats.deletes += run.to - i;
				i = run.to;
				continue;
			}
			pfree(recs);
			sift_manifest_route_reset(&st->routing);
			continue;
		}
		if (!sift_l0_lock_range(rel, route->part_id, route->key_lo, route->key_hi, &e))
		{
			uint64		id = route->part_id;

			sift_manifest_route_reset(&st->routing);
			sift_manifest_lock_part(rel, &id, &key, &e);
		}
		run = delete_run(ds, i, e.key_lo, e.key_hi);
		recs = run_recs(ds.v, &run, &nrecs, at_end);
		blocked_slab = sift_del_route(rel, e.part_id, e.key_lo, recs, nrecs, &st->spec);
		sift_part_lock_release(rel, e.part_id, SIFT_PART_CHANGE, ExclusiveLock);
		pfree(recs);
		sift_del_route_finish(rel, e.part_id, e.key_lo, &st->spec, blocked_slab);
		sift_route_stats.deletes += run.to - i;
		i = run.to;
	}
}

void
sift_stage_flush_deletes(Relation rel, SiftTxnStage *st, bool at_end)
{
	MemoryContext scratch;
	MemoryContext caller;

	if (st->ndels == 0)
		return;
	scratch = sift_mem_allocset_create(TopTransactionContext, "sift stage deletes");
	caller = MemoryContextSwitchTo(scratch);
	write_deletes(rel, st, at_end);
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(scratch);
	st->ndels = 0;
	st->dels_disordered = false;
	sift_stage_del_index_reset(st);
}

static int
block_cmp(const void *a, const void *b)
{
	BlockNumber x = *(const BlockNumber *) a,
				y = *(const BlockNumber *) b;

	return (x > y) - (x < y);
}

/* The pages of the rows a serializable transaction staged deletes of, each once: none for another isolation level, which leaves no read/write dependency */
BlockNumber *
sift_stage_del_pages(const SiftTxnStage *st, int *n)
{
	BlockNumber *pages;

	*n = 0;
	if (st->ndels == 0 || !IsolationIsSerializable())
		return NULL;
	pages = palloc(st->ndels * sizeof(BlockNumber));
	for (int i = 0; i < st->ndels; i++)
		pages[i] = (BlockNumber) (st->dels[i].tid >> 16);
	qsort(pages, st->ndels, sizeof(BlockNumber), block_cmp);
	for (int i = 0; i < st->ndels; i++)
		if (*n == 0 || pages[*n - 1] != pages[i])
			pages[(*n)++] = pages[i];
	return pages;
}

/* The deletes reach the readers when they are written, not when they are staged: a serializable reader that locked one of their pages since did not see them */
void
sift_stage_conflict_in(Relation rel, BlockNumber *pages, int n)
{
	for (int i = 0; i < n; i++)
		CheckForSerializableConflictIn(rel, NULL, pages[i]);
	if (pages != NULL)
		pfree(pages);
}

/* Drops the deletes of the runs that were written with the rows of their partition */
static void
drop_done_deletes(SiftTxnStage *st)
{
	int			kept = 0;

	sift_phase_visit(sift_resource_id(col_stage_flush, drop_done_deletes_visits, count));
	for (int i = 0; i < st->ndels; i++)
		if (!st->dels[i].written)
			st->dels[kept++] = st->dels[i];
	st->ndels = kept;
}

/* The wide values of the rows go to their own extents here and nowhere sooner: a transaction that aborts has written none */
static void
spill_wide_blobs(Relation rel, SiftRowBuf *rb)
{
	const SiftF2HostOps *host = sift_f2_store_open(rel)->host;

	if (host->spill_wide_blobs != NULL)
		host->spill_wide_blobs(rel, rb);
}

typedef struct StageWideReleaseCtx
{
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *ext;
} StageWideReleaseCtx;

static void
collect_stage_wide_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	StageWideReleaseCtx *ctx = arg;
	SiftRowBuf *mrb = (SiftRowBuf *) rb;

	if (mrb->xpay != NULL && mrb->xpay[col] != NULL && mrb->xpay[col][row] != NULL)
		ctx->host->release_wide_ref(ctx->rel, mrb->xpay[col][row], mrb->xplen[col][row], ctx->ext);
	/* Prevent a second unwind from releasing the same blob extents twice. */
	mrb->tag[col][row] = SIFT_COLTAG_NONE;
	if (mrb->xpay != NULL && mrb->xpay[col] != NULL)
	{
		mrb->xpay[col][row] = NULL;
		mrb->xplen[col][row] = 0;
	}
}

static void
disarm_wide_cb(const SiftRowBuf *rb, int col, int row, void *arg pg_attribute_unused())
{
	SiftRowBuf *mrb = (SiftRowBuf *) rb;

	mrb->tag[col][row] = SIFT_COLTAG_NONE;
	if (mrb->xpay != NULL && mrb->xpay[col] != NULL)
	{
		mrb->xpay[col][row] = NULL;
		mrb->xplen[col][row] = 0;
	}
}

static void
disarm_rb_wide_blobs(SiftRowBuf *rb, int r0, int r1)
{
	if (rb == NULL || rb->tag == NULL)
		return;
	sift_rowbuf_visit_top_tag(rb, SIFT_COLTAG_WIDE_BLOB, r0, r1, disarm_wide_cb, NULL);
}

static void
release_rb_wide_blobs(Relation rel, SiftRowBuf *rb)
{
	const SiftF2HostOps *host;
	SiftExtVec *ext;
	StageWideReleaseCtx ctx;

	if (rb == NULL || rb->n == 0 || rb->tag == NULL)
		return;
	host = sift_f2_store_open(rel)->host;
	if (host == NULL || host->release_wide_ref == NULL)
		return;
	ext = palloc0(sizeof(*ext));
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		ctx = (StageWideReleaseCtx) {.rel = rel, .host = host, .ext = ext};
		sift_rowbuf_visit_top_tag(rb, SIFT_COLTAG_WIDE_BLOB, 0, rb->n, collect_stage_wide_cb, &ctx);
		if (ext->n > 0)
			sift_fsm_release(rel, ext->ext, ext->n, InvalidFullTransactionId);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	if (ext->ext != NULL)
		pfree(ext->ext);
	pfree(ext);
	RESUME_INTERRUPTS();
}

static void
release_stage_wide_blobs(Relation rel, SiftTxnStage *st)
{
	if (st == NULL)
		return;
	for (int i = 0; i < st->nparts; i++)
		release_rb_wide_blobs(rel, st->parts[i].rb);
}

static bool
fused_run(Relation rel, const SiftStagePart *p, const DelRun *run)
{
	return run != NULL && p->rb->n < SIFT_L0_FUSE_ROWS && run->to - run->from < SIFT_BULK_DEL_MIN &&
		!sift_l0_hot_active(rel, p->part_id);
}

/* The rows of a partition of an index over a heap as references to the tuples the heap holds: the rows are not written */
static SiftL0Append
append_refs(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run)
{
	uint32		n = p->rb->n;
	SiftL0HeapRef *refs = palloc(n * sizeof(SiftL0HeapRef));
	SiftL0Append done = SIFT_L0_NO_ROOM;

	SiftL0Bounds bounds = p->l0_bounds;

	for (uint32 r = 0; r < n; r++)
	{
		refs[r] = (SiftL0HeapRef) {.xmin = p->rb->xmin[r]};
		sift_f2_tid_set(&refs[r].ctid, p->rb->tid[r]);
	}
	if (fused_run(rel, p, run))
	{
		int			nrecs;
		SiftPendDelRec *recs = run_recs(st->dels, run, &nrecs, true);

		done = sift_l0_href_append_deleting(rel, p->part_id, p->key_lo, p->key_hi, refs, n, &bounds, recs, nrecs);
		run->done = done == SIFT_L0_APPENDED;
		pfree(recs);
	}
	if (done == SIFT_L0_NO_ROOM)
		done = sift_l0_href_append(rel, p->part_id, p->key_lo, p->key_hi, refs, n, &st->spec, &bounds, st->bulk_rows == 0);
	pfree(refs);
	return done;
}

/* The rows of a partition as one batch of its micro-slab, with the deletes of the run when few of both are written */
static SiftL0Append
append_slab(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, volatile bool *committed)
{
	SiftL0Append done = SIFT_L0_NO_ROOM;

	SiftL0Bounds bounds = p->l0_bounds;

	sift_rowbuf_sort(p->rb, &st->spec);
	if (fused_run(rel, p, run))
	{
		int			nrecs;
		SiftPendDelRec *recs = run_recs(st->dels, run, &nrecs, true);

		done = sift_l0_slab_append_deleting(rel, p->part_id, p->key_lo, p->key_hi, p->rb, &bounds, recs, nrecs, committed);
		run->done = done == SIFT_L0_APPENDED;
		pfree(recs);
	}
	return done == SIFT_L0_NO_ROOM ? sift_l0_slab_append(rel, p->part_id, p->key_lo, p->key_hi, p->rb, &st->spec, &bounds, committed) : done;
}

/* The part goes to the manifest while the partition is still the one its rows were routed to; false, the part given back, when a split or a merge changed it */
static bool
commit_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, SiftPartDesc *d, volatile bool *committed)
{
	SiftPartitionEntry now;

	if (!sift_l0_lock_range(rel, p->part_id, p->key_lo, p->key_hi, &now))
	{
		sift_compact_release_outputs(rel, p->part_id, d, 1);
		return false;
	}
	sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = p->part_id,.key_lo = p->key_lo,.add_parts = d,.nadd = 1,
		.key_sig = sift_f2_spec_key_sig(&st->spec),.committed = committed});
	sift_part_lock_release(rel, p->part_id, SIFT_PART_CHANGE, ExclusiveLock);
	if (committed != NULL && *committed)
		sift_col_plan_synopsis_refresh(rel, rel->rd_rel->relkind != RELKIND_INDEX, true);
	return true;
}

/*
 * The rows of a partition as a part: written with no lock, which is taken only to commit it; a part the manifest no longer has room for goes back. The extents of a part that an error
 * (a cancel, a lock_timeout while the lock is awaited) leaves unnamed are the next sweep's
 */
static SiftL0Append
write_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, volatile bool *compressed)
{
	uint16		level = p->rb->n >= SIFT_L0_TO_L1_DIRECT_ROWS ? 1 : 0;
	SiftCompressTier tier = level > 0 ? SIFT_TIER_WARM_L1 : SIFT_TIER_HOT_L0;
	SiftColIn  *cols = palloc(Max(st->spec.ncols, 1) * sizeof(SiftColIn));
	SiftRows	r;
	SiftPartDesc d = {0};
	volatile bool written = false;
	volatile bool committed = false;
	bool		applied = false;
	MemoryContext old_cx;

	sift_rowbuf_sort(p->rb, &st->spec);
	sift_rowbuf_cluster(p->rb, &st->spec, tier);
	r = sift_rowbuf_rows(p->rb, cols, &st->spec);
	r.bulk_tail = st->bulk_rows > 0 && p->rb->n >= sift_f2_granule_rows();
	SIFT_L0_NOTE_IF(level > 0, SIFT_L0_EV_DIRECT_L1);
	d = sift_part_write_rows(rel, (uint32) p->part_id, sift_manifest_new_gen(rel, 1), level, tier, &r);
	written = true;
	old_cx = CurrentMemoryContext;
	PG_TRY();
	{
		applied = commit_part(rel, st, p, &d, &committed);
		written = false;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (written && !committed)
			sift_compact_release_outputs_quiet(rel, p->part_id, &d, 1);
		else if (committed)
			disarm_rb_wide_blobs(p->rb, 0, p->rb->n);
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	*compressed = level > 0;
	return applied ? SIFT_L0_APPENDED : SIFT_L0_MOVED;
}

static SiftL0Append
flush_values(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, bool *wrote_compressed)
{
	MemoryContext old_cx = CurrentMemoryContext;
	volatile bool committed = false;
	SiftL0Append volatile done = SIFT_L0_NO_ROOM;
	volatile bool compressed = false;

	PG_TRY();
	{
		spill_wide_blobs(rel, p->rb);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "stage_route_moved") != NULL)
			done = SIFT_L0_MOVED;
		else
#endif
		{
			if (st->bulk_rows == 0 && p->rb->n < SIFT_L0_MICRO_MIN && !layout_uncommitted(rel))
				done = append_slab(rel, st, p, run, &committed);
			if (done == SIFT_L0_NO_ROOM)
				done = write_part(rel, st, p, &compressed);
		}
		/* Disarm wide-blob ownership immediately on commit so a post-commit error cannot free live extents. */
		if (done == SIFT_L0_APPENDED)
			disarm_rb_wide_blobs(p->rb, 0, p->rb->n);
	}
	PG_CATCH();
	{
		ErrorData *err;

		MemoryContextSwitchTo(old_cx);
		if (committed)
			disarm_rb_wide_blobs(p->rb, 0, p->rb->n);
		err = CopyErrorData();
		FlushErrorState();
		release_rb_wide_blobs(rel, p->rb);
		sift_fsm_note_orphans(&rel->rd_locator);
		sift_error_rethrow(err);
	}
	PG_END_TRY();
	*wrote_compressed |= compressed;
	return done;
}

/* The context goes with what it held, which is given back to the system */
static void
end_scratch(MemoryContext scratch)
{
	sift_mem_release_os(MemoryContextMemAllocated(scratch, true));
	MemoryContextDelete(scratch);
}

static SiftL0Append
flush_ref_values(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, bool *wrote_compressed)
{
	uint64 budget = sift_stage_bulk_budget();

	for (int first = 0, next = 0; first < p->rb->n; first = next)
	{
		MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift stage heap values");
		MemoryContext old = MemoryContextSwitchTo(scratch);
		SiftStagePart chunk = *p;
		SiftL0Append done = SIFT_L0_APPENDED;

		chunk.rb = sift_rowbuf_new(&st->spec);
		sift_href_stage_values(rel, chunk.rb, p->rb, &next, budget);
		if (chunk.rb->n > 0)
			done = flush_values(rel, st, &chunk, first == 0 && next == p->rb->n ? run : NULL, wrote_compressed);
		if (done == SIFT_L0_MOVED)
			release_rb_wide_blobs(rel, chunk.rb);
		MemoryContextSwitchTo(old);
		end_scratch(scratch);
		if (done == SIFT_L0_MOVED)
		{
			sift_stage_forget_prefix(st, p, first);
			return done;
		}
	}
	return SIFT_L0_APPENDED;
}

/* Each subtransaction answers for its own rows: an abort of one takes back the derived demand of its rows only */
static void
note_flushed_rows(Relation rel, const SiftRowBuf *rb, SiftBaseChange change)
{
	sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
	for (int r = 0, end; r < rb->n; r = end)
	{
		for (end = r + 1; end < rb->n && rb->subxid[end] == rb->subxid[r]; end++)
			;
		sift_derived_queue_change(rel, change, rb->subxid[r], end - r, false);
	}
}

static SiftL0Append
flush_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftL0Append done = SIFT_L0_NO_ROOM;
	bool		compressed = false;

	if (p->rb->n == 0)
		return SIFT_L0_APPENDED;
	if (st->row_source != SIFT_STAGE_VALUES && p->rb->n <= SIFT_L0_HEAPREF_BATCH_MAX)
		done = append_refs(rel, st, p, run);
	if (done == SIFT_L0_NO_ROOM)
		done = st->row_source == SIFT_STAGE_HEAP_REFS ? flush_ref_values(rel, st, p, run, &compressed)
														: flush_values(rel, st, p, run, &compressed);
	if (done == SIFT_L0_APPENDED)
	{
		if (store->host->reset_shred_keys != NULL)
			store->host->reset_shred_keys(rel, store);
		note_flushed_rows(rel, p->rb, compressed ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS);
	}
	return done;
}

/* The partition whose buffer holds the most memory: the one a flush frees the most with */
static SiftStagePart *
largest_buffer(SiftTxnStage *st)
{
	SiftStagePart *big = &st->parts[0];

	for (int i = 1; i < st->nparts; i++)
		if (st->parts[i].rb->mem_bytes > big->rb->mem_bytes)
			big = &st->parts[i];
	return big;
}

/*
 * The buffer of a partition that holds the flush count is written at once; the largest buffer when all of them hold the budget (checked for each row: the memory of the buffers is counted as rows
 * are added). The part is written in a context of its own, which goes with it: what the write holds (the encoded granules, the dictionaries, the zones) is the size of the part, which a
 * statement that loads a whole table would keep to its end otherwise. The flush count was estimated from the first rows, which carry the fixed memory of the buffers: a buffer that reaches it counts
 * again from its own rows, and holds more of them when the budget does. When no row is left in the stage, every key it held is in the partitions and the entries of the index in the
 * registry of unique keys (col/f2/uniq/shm.h) go.
 */
void
sift_stage_bulk_check(Relation rel, SiftTxnStage *st, SiftStagePart *p)
{
	SiftStagePart *victim;
	MemoryContext scratch;
	MemoryContext caller;
	bool volatile written = false;

	if (p->rb->n == (int) st->bulk_rows)
		st->bulk_rows = Max(st->bulk_rows, sift_batch_flush_rows(st->bulk_budget, p->rb->mem_bytes / p->rb->n));
	if (p->rb->n < (int) st->bulk_rows && st->mem_bytes < st->bulk_budget)
		return;
	victim = p->rb->n >= (int) st->bulk_rows ? p : largest_buffer(st);
	scratch = sift_mem_allocset_create(TopTransactionContext, "sift stage bulk flush");
	caller = MemoryContextSwitchTo(scratch);
	PG_TRY();
	{
		written = flush_part(rel, st, victim, NULL) != SIFT_L0_MOVED;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(caller);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		release_rb_wide_blobs(rel, victim->rb);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		end_scratch(scratch);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(caller);
	end_scratch(scratch);
	if (written)
	{
		const SiftF2HostOps *host = sift_f2_store_open(rel)->host;

		sift_stage_renew_part(st, victim);
		if (host->on_stage_written != NULL)
			host->on_stage_written(rel);
	}
	else
		sift_stage_flush_rows(rel, st, false);
	if (st->total_rows == 0)
		sift_uniq_shm_release(&rel->rd_locator);
}

static DelRun
run_of(const SiftTxnStage *st, const SiftStagePart *p)
{
	int			lo = 0,
				hi = st->ndels;

	while (lo < hi)
	{
		int			mid = lo + ((hi - lo) >> 1);

		if (memcmp(st->dels[mid].key, p->key_lo, SIFT_BOUND_BYTES) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return delete_run((DelSet) {.v = st->dels,.n = st->ndels}, lo, p->key_lo, p->key_hi);
}

static void
top_xid_rows(SiftRowBuf *rb)
{
	TransactionId top = GetTopTransactionId();

	for (int r = 0; r < rb->n; r++)
		if (TransactionIdIsNormal(rb->xmin[r]))
			rb->xmin[r] = top;
}

/* The rows of the buffers again by the partitions of the manifest as it is now (a split or a merge changed it since they were routed), one old buffer at a time: it is freed once its rows are in the new ones, so the rows are never held three times */
static void
reroute(Relation rel, SiftTxnStage *st)
{
	SiftStagePart * volatile old = st->parts;
	int volatile nold = st->nparts;
	MemoryContext prev;

	sift_phase_visit(sift_resource_id(col_stage_flush, reroute_visits, count));
	st->parts = NULL;
	st->nparts = 0;
	st->cap_parts = 0;
	sift_stage_reset_parts(st);
	prev = CurrentMemoryContext;
	sift_manifest_route_reset(&st->routing);
	PG_TRY();
	{
		for (int i = 0; i < nold; i++)
		{
			SiftRowBuf *from = old[i].rb;

			for (int r = 0; r < from->n; r++)
			{
				SiftStagePart *p = sift_stage_part_get(rel, st, from->keys[r]);

				sift_rowbuf_copy_row(p->rb, from, r, from->xmin[r], from->cmin[r], from->subxid[r]);
				disarm_rb_wide_blobs(from, r, r + 1);
				sift_stage_row_added(st, p, from->tid[r]);
			}
			sift_rowbuf_free(old[i].rb);
			old[i].rb = NULL;
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(prev);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		for (int i = 0; i < nold; i++)
			release_rb_wide_blobs(rel, old[i].rb);
		release_stage_wide_blobs(rel, st);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		if (old != NULL)
			pfree(old);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (old != NULL)
		pfree(old);
}

/*
 * Writes the rows the transaction staged. at_end: the transaction is about to commit or prepare, so what is staged is its own and that of its committed subtransactions (an
 * aborted one dropped its rows): they are written under the top transaction id, which is one version of a batch where the subtransactions are one each, and which no reader asks
 * pg_subtrans about. The deletes go with the rows of their partition when few of both are written.
 */
/*
 * Each buffer for its partition, which the writes lock themselves for as long as they change it: the writers of a hot partition go to its directory without the lock. False when a split or a merge
 * took a partition since the manifest was read, with the buffers of the partitions before it written and renewed
 */
typedef struct FlushedPart
{
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
} FlushedPart;

static void
note_flushed_part(FlushedPart **flushed, int *nflushed, int *cap, const SiftStagePart *p)
{
	if (*nflushed == *cap)
	{
		*cap = *cap > 0 ? *cap * 2 : 16;
		*flushed = *flushed != NULL ? repalloc(*flushed, *cap * sizeof(FlushedPart)) : palloc(*cap * sizeof(FlushedPart));
	}
	(*flushed)[*nflushed].part_id = p->part_id;
	memcpy((*flushed)[*nflushed].key_lo, p->key_lo, SIFT_BOUND_BYTES);
	(*nflushed)++;
}

static bool
flush_parts(Relation rel, SiftTxnStage *st, bool at_end, FlushedPart **flushed, int *nflushed, int *cap)
{
	const bool maintain = sift_maint_here_available();

	sift_phase_visit(sift_resource_id(col_stage_flush, flush_parts_visits, count));
	for (int i = 0; i < st->nparts; i++)
	{
		SiftStagePart *p = &st->parts[i];

		CHECK_FOR_INTERRUPTS();
		if (p->rb->n == 0)
			continue;
		DelRun run = at_end ? run_of(st, p) : (DelRun) {0};

		if (flush_part(rel, st, p, run.from < run.to ? &run : NULL) == SIFT_L0_MOVED)
			return false;
		if (run.done)
		{
			for (int j = run.from; j < run.to; j++)
				st->dels[j].written = true;
			sift_route_stats.deletes += run.to - run.from;
		}
		if (maintain)
			note_flushed_part(flushed, nflushed, cap, p);
		sift_stage_renew_part(st, p);
	}
	return true;
}

static void
write_stage(Relation rel, SiftTxnStage *st, bool at_end)
{
	MemoryContext old_cx = CurrentMemoryContext;
	bool volatile pinned = false;
	FlushedPart *flushed = NULL;
	int			nflushed = 0,
				cap = 0;

	sift_phase_visit(sift_resource_id(col_stage_flush, write_stage_visits, count));
	if (st->nparts == 0)
		return;
	if (at_end)
	{
		sift_stage_cancel_staged(st);
		for (int i = 0; i < st->nparts; i++)
			top_xid_rows(st->parts[i].rb);
		sort_deletes((DelSet) {.v = st->dels,.n = st->ndels});
		st->dels_disordered = true;
	}
	PG_TRY();
	{
		if (!flush_parts(rel, st, at_end, &flushed, &nflushed, &cap))
		{
			if (at_end)
				drop_done_deletes(st);
			LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
			pinned = true;
			reroute(rel, st);
			bool written = flush_parts(rel, st, at_end, &flushed, &nflushed, &cap);

			SIFT_INVARIANT(written, "sift index \"%s\": partition ownership changed while splits and merges were locked out", RelationGetRelationName(rel));
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
			pinned = false;
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		if (pinned)
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		release_stage_wide_blobs(rel, st);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_stage_reset_parts(st);
	if (flushed != NULL)
	{
		SiftPartitionEntry *entries = palloc(nflushed * sizeof(SiftPartitionEntry));
		int			n = 0;

		for (int i = 0; i < nflushed; i++)
			n += sift_manifest_find_entry(rel, flushed[i].part_id, flushed[i].key_lo, &entries[n]);
		sift_f2_maint_note_flushes(rel, entries, n);
		pfree(entries);
		pfree(flushed);
	}
	if (at_end)
	{
		drop_done_deletes(st);
		sift_stage_del_index_reset(st);
	}
}

#ifdef SIFT_TESTING
uint64		sift_stage_flushes = 0;
#endif

/*
 * The buffers that writing parts takes are the flush's own: a statement that flushes at each full index page does not keep them in its executor context. The context hangs from the
 * transaction, not from the caller's: an error leaves it behind, and a long-lived caller context (the message of an apply worker) would keep it until the process ends.
 */
void
sift_stage_flush_rows(Relation rel, SiftTxnStage *st, bool at_end)
{
	MemoryContext scratch = sift_mem_allocset_create(TopTransactionContext, "sift stage flush");
	MemoryContext caller = MemoryContextSwitchTo(scratch);

#ifdef SIFT_TESTING
	sift_stage_flushes += st->nparts > 0 || st->ndels > 0;
#endif
	write_stage(rel, st, at_end);
	sift_cdi_cache_staged_changed(st);
	MemoryContextSwitchTo(caller);
	end_scratch(scratch);
	if (st->host_stage != NULL)
	{
		st->host_event(rel, st, at_end ? SIFT_STAGE_FLUSH_AT_END : SIFT_STAGE_FLUSH, 0, 0);
		if (st->nparts > 0)
		{
			scratch = sift_mem_allocset_create(TopTransactionContext, "sift stage flush");
			caller = MemoryContextSwitchTo(scratch);
			write_stage(rel, st, at_end);
			sift_cdi_cache_staged_changed(st);
			MemoryContextSwitchTo(caller);
			end_scratch(scratch);
		}
	}
	if (sift_f2_store_open(rel)->host->on_stage_written != NULL)
		sift_f2_store_open(rel)->host->on_stage_written(rel);
}
