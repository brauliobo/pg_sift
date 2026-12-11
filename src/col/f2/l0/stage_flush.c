/*
 * col/f2/l0/stage_flush.c - primitive 1: the rows and the deletes a transaction staged (col/f2/l0/stage.c) are written for the partitions they belong to.
 */
#include "core/host.h"

#include "core/derived.h"
#include "col/granule/granule.h"

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "miscadmin.h"
#include "storage/predicate.h"

#include "col/f2/compact/compact.h"
#include "col/f2/cache.h"
#include "col/f2/del/delete.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/batch.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/stage_int.h"
#include "col/f2/uniq/shm.h"
#include "col/pg.h"
#include "core/errctx.h"
#include "core/shm/dsmreg.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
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

/* The times a flush reads the partitions again after a split or a merge took one it was about to write */
#define SIFT_STAGE_ROUTE_TRIES	8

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

/* The deletes of a partition (the entry of the manifest read it was cut by): v[from, to) of the sorted deletes of the transaction */
typedef struct DelRun
{
	int			entry;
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

/* The deletes of the transaction sorted by key, cut into the runs of the partitions they belong to: the entries ascend as the deletes do, so one cursor over the entries serves them all */
static DelRun *
del_runs(const DelSet *ds, const SiftManifestRead *mr, int *nruns)
{
	DelRun	   *runs = palloc(Max(Min(ds->n, mr->n), 1) * sizeof(DelRun));
	int			m = 0;

	*nruns = 0;
	for (int i = 0, j; i < ds->n; i = j)
	{
		int			nupdates = ds->v[i].is_update;
		while (m + 1 < mr->n && memcmp(mr->entries[m + 1].key_lo, ds->v[i].key, SIFT_BOUND_BYTES) <= 0)
			m++;
		for (j = i + 1; j < ds->n && (m + 1 >= mr->n || memcmp(ds->v[j].key, mr->entries[m + 1].key_lo, SIFT_BOUND_BYTES) < 0); j++)
			nupdates += ds->v[j].is_update;
		runs[(*nruns)++] = (DelRun) {.entry = m,.from = i,.to = j,.nupdates = nupdates};
	}
	return runs;
}

static void
retries_exhausted(Relation rel)
{
	ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					errmsg("sift index \"%s\": its partitions were split or merged %d times while the transaction wrote its rows", RelationGetRelationName(rel), SIFT_STAGE_ROUTE_TRIES)));
}

/* The upper bound of the partition at of the manifest read: the lower bound of the next one, NULL for the last */
static const uint8 *
key_hi_of(const SiftManifestRead *mr, int at)
{
	return at + 1 < mr->n ? mr->entries[at + 1].key_lo : NULL;
}

/* The partition at of the manifest read, with its lock: a split or a merge holds it to change the partition, so nothing changes it until the writer gives it back. False, and no lock, when the manifest has changed that partition since the read */
static bool
lock_partition(Relation rel, const SiftManifestRead *mr, int at)
{
	SiftPartitionEntry e;

	return sift_l0_lock_range(rel, mr->entries[at].part_id, mr->entries[at].key_lo, key_hi_of(mr, at), &e);
}

/* The deletes of the runs from run on are the ones that are left: the earlier ones were written */
static void
keep_deletes_from(DelSet *ds, const DelRun *run)
{
	ds->v += run->from;
	ds->n -= run->from;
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
sorted_deletes(const SiftTxnStage *st)
{
	DelSet		ds = {.v = palloc(st->ndels * sizeof(SiftStageDel)),.n = st->ndels};

	memcpy(ds.v, st->dels, st->ndels * sizeof(SiftStageDel));
	sort_deletes(ds);
	return ds;
}

/* The deletes of the transaction for the partitions they belong to, after its rows; at the end the transaction's top xid ends them, the command stays. A partition that a split or a merge took since the manifest was read is read again with the deletes that are left */
static void
write_deletes(Relation rel, const SiftTxnStage *st, bool at_end)
{
	DelSet		ds = sorted_deletes(st);

	for (int tries = 0; ds.n > 0; tries++)
	{
		SiftManifestRead mr = tries == 0 ? st->routing : sift_plan_cache_directory(rel);
		int			nruns;
		DelRun	   *runs = del_runs(&ds, &mr, &nruns);
		int			i = 0;

		for (; i < nruns && lock_partition(rel, &mr, runs[i].entry); i++)
		{
			const SiftPartitionEntry *e = &mr.entries[runs[i].entry];
			int			nrecs;
			SiftPendDelRec *recs = run_recs(ds.v, &runs[i], &nrecs, at_end);

			BlockNumber blocked_slab = sift_del_route(rel, e->part_id, e->key_lo, recs, nrecs, &st->spec);

			sift_part_lock_release(rel, e->part_id, SIFT_PART_CHANGE, ExclusiveLock);
			pfree(recs);
			sift_del_route_finish(rel, e->part_id, e->key_lo, &st->spec, blocked_slab);
		}
		if (i == nruns)
			break;
		if (tries + 1 == SIFT_STAGE_ROUTE_TRIES)
			retries_exhausted(rel);
		keep_deletes_from(&ds, &runs[i]);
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
drop_done_deletes(SiftTxnStage *st, const DelRun *runs, int nruns)
{
	int			kept = 0;

	for (int r = 0; r < nruns; r++)
		for (int i = runs[r].from; i < runs[r].to && !runs[r].done; i++)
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

/* References name tuples of a heap. A sift_table stores virtual addresses, so an index on it keeps the rows. */
static bool
index_over_heap(Relation rel)
{
	Relation	heap;
	bool		heapam;

	if (rel->rd_rel->relkind != RELKIND_INDEX)
		return false;
	heap = relation_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock);
	heapam = heap->rd_rel->relam == HEAP_TABLE_AM_OID;
	relation_close(heap, AccessShareLock);
	return heapam;
}

/* The rows of a partition of an index over a heap as references to the tuples the heap holds: the rows are not written */
static SiftL0Append
append_refs(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, const uint8 *key_hi)
{
	uint32		n = p->rb->n;
	SiftL0HeapRef *refs = palloc(n * sizeof(SiftL0HeapRef));
	SiftL0Append done = SIFT_L0_NO_ROOM;

	for (uint32 r = 0; r < n; r++)
	{
		refs[r] = (SiftL0HeapRef) {.xmin = p->rb->xmin[r]};
		sift_f2_tid_set(&refs[r].ctid, p->rb->tid[r]);
	}
	if (fused_run(rel, p, run))
	{
		int			nrecs;
		SiftPendDelRec *recs = run_recs(st->dels, run, &nrecs, true);

		done = sift_l0_href_append_deleting(rel, p->part_id, p->key_lo, key_hi, refs, n, recs, nrecs);
		run->done = done == SIFT_L0_APPENDED;
		pfree(recs);
	}
	if (done == SIFT_L0_NO_ROOM)
		done = sift_l0_href_append(rel, p->part_id, p->key_lo, key_hi, refs, n, &st->spec, st->bulk_rows == 0);
	pfree(refs);
	return done;
}

/* The rows of a partition as one batch of its micro-slab, with the deletes of the run when few of both are written */
static SiftL0Append
append_slab(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, const uint8 *key_hi, volatile bool *committed)
{
	SiftL0Append done = SIFT_L0_NO_ROOM;

	sift_rowbuf_sort(p->rb, &st->spec);
	if (fused_run(rel, p, run))
	{
		int			nrecs;
		SiftPendDelRec *recs = run_recs(st->dels, run, &nrecs, true);

		done = sift_l0_slab_append_deleting(rel, p->part_id, p->key_lo, key_hi, p->rb, recs, nrecs, committed);
		run->done = done == SIFT_L0_APPENDED;
		pfree(recs);
	}
	return done == SIFT_L0_NO_ROOM ? sift_l0_slab_append(rel, p->part_id, p->key_lo, key_hi, p->rb, &st->spec, committed) : done;
}

/* The part goes to the manifest while the partition is still the one its rows were routed to; false, the part given back, when a split or a merge changed it */
static bool
commit_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, const uint8 *key_hi, SiftPartDesc *d, volatile bool *committed)
{
	SiftPartitionEntry now;

	if (!sift_l0_lock_range(rel, p->part_id, p->key_lo, key_hi, &now))
	{
		sift_compact_release_outputs(rel, p->part_id, d, 1);
		return false;
	}
	sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = p->part_id,.key_lo = p->key_lo,.add_parts = d,.nadd = 1,
		.key_sig = sift_f2_spec_key_sig(&st->spec),.committed = committed});
	sift_part_lock_release(rel, p->part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return true;
}

/*
 * The rows of a partition as a part: written with no lock, which is taken only to commit it; a part the manifest no longer has room for goes back. The extents of a part that an error
 * (a cancel, a lock_timeout while the lock is awaited) leaves unnamed are the next sweep's
 */
static SiftL0Append
write_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, const uint8 *key_hi, volatile bool *compressed)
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
		applied = commit_part(rel, st, p, key_hi, &d, &committed);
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

/*
 * Writes the rows of one partition as references or a slab batch when they are few, else as a part; SIFT_L0_MOVED, with none of them written, when a split or a merge changed the partition.
 * The extents the wide values spill to and those of the part are named by nothing until the commit: an error before it gives back the wide values and leaves the part to the orphan sweep
 */
static SiftL0Append
flush_part(Relation rel, SiftTxnStage *st, SiftStagePart *p, DelRun *run, const uint8 *key_hi)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftL0Append volatile done = SIFT_L0_NO_ROOM;
	volatile bool compressed = false;

	if (p->rb->n == 0)
		return SIFT_L0_APPENDED;
	if (!st->by_value && store->host->host_kind == SIFT_F2_HOST_INDEX && p->rb->n <= SIFT_L0_HEAPREF_BATCH_MAX && index_over_heap(rel))
		done = append_refs(rel, st, p, run, key_hi);
	if (done == SIFT_L0_NO_ROOM)
	{
		MemoryContext old_cx = CurrentMemoryContext;
		volatile bool committed = false;

		PG_TRY();
		{
			spill_wide_blobs(rel, p->rb);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "stage_route_moved") != NULL)
				done = SIFT_L0_MOVED;
			else
#endif
			{
				if (p->rb->n < SIFT_L0_MICRO_MIN && !layout_uncommitted(rel))
					done = append_slab(rel, st, p, run, key_hi, &committed);
				if (done == SIFT_L0_NO_ROOM)
					done = write_part(rel, st, p, key_hi, &compressed);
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
	}
	if (done == SIFT_L0_APPENDED)
	{
		if (store->host->reset_shred_keys != NULL)
			store->host->reset_shred_keys(rel, store);
		sift_derived_request_for_base_part(rel, p->part_id, compressed);
	}
	return done;
}

/* The context goes with what it held, which is given back to the system */
static void
end_scratch(MemoryContext scratch)
{
	sift_mem_release_os(MemoryContextMemAllocated(scratch, true));
	MemoryContextDelete(scratch);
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
	int			at;

	if (p->rb->n == (int) st->bulk_rows)
		st->bulk_rows = Max(st->bulk_rows, sift_batch_flush_rows(st->bulk_budget, p->rb->mem_bytes / p->rb->n));
	if (p->rb->n < (int) st->bulk_rows && st->mem_bytes < st->bulk_budget)
		return;
	victim = p->rb->n >= (int) st->bulk_rows ? p : largest_buffer(st);
	scratch = sift_mem_allocset_create(TopTransactionContext, "sift stage bulk flush");
	caller = MemoryContextSwitchTo(scratch);
	PG_TRY();
	{
		at = sift_stage_route(&st->routing, victim->key_lo);
		written = flush_part(rel, st, victim, NULL, key_hi_of(&st->routing, at)) != SIFT_L0_MOVED;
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

/* The run of the deletes of the partition: the runs ascend by the lower bound of their entry, as the parts do */
static DelRun *
run_of(DelRun *runs, int nruns, const SiftManifestRead *mr, const SiftStagePart *p)
{
	int			lo = 0,
				hi = nruns;

	while (lo < hi)
	{
		int			mid = lo + ((hi - lo) >> 1);

		if (memcmp(mr->entries[runs[mid].entry].key_lo, p->key_lo, SIFT_BOUND_BYTES) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < nruns && mr->entries[runs[lo].entry].part_id == p->part_id ? &runs[lo] : NULL;
}

static void
top_xid_rows(SiftRowBuf *rb)
{
	TransactionId top = GetTopTransactionId();

	for (int r = 0; r < rb->n; r++)
		if (TransactionIdIsNormal(rb->xmin[r]))
			rb->xmin[r] = top;
}

/*
 * A row the transaction staged and deleted again (an INSERT its own DELETE or UPDATE ended) is in no snapshot a later statement can have: at the commit, when no subtransaction can roll back
 * either of the two, both are dropped, and nothing of the row is ever written. The rows and the deletes are matched by the address of the version.
 */
typedef struct Cancel
{
	uint64	   *dead;			/* the addresses of the staged deletes, ascending */
	int			ndead;
	bool	   *hit;
} Cancel;

static bool
cancels(SiftRowBuf *rb, int r, void *arg)
{
	Cancel	   *c = arg;
	const uint64 *at = bsearch(&rb->tid[r], c->dead, c->ndead, sizeof(uint64), sift_stage_addr_cmp);

	if (at == NULL)
		return false;
	c->hit[at - c->dead] = true;
	return true;
}

static void
cancel_staged(SiftTxnStage *st)
{
	Cancel		c = {.ndead = st->ndels};
	int			kept = 0;
	int			cancelled = 0;

	if (st->ndels == 0)
		return;
	c.dead = palloc(st->ndels * sizeof(uint64));
	for (int i = 0; i < st->ndels; i++)
		c.dead[i] = st->dels[i].tid;
	qsort(c.dead, st->ndels, sizeof(uint64), sift_stage_addr_cmp);
	c.hit = palloc0(st->ndels * sizeof(bool));
	for (int i = 0; i < st->nparts; i++)
	{
		cancelled += sift_rowbuf_drop_if(st->parts[i].rb, cancels, &c);
		sift_stage_part_changed(st, &st->parts[i]);
	}
	if (cancelled == 0)
	{
		pfree(c.dead);
		pfree(c.hit);
		return;
	}
	sift_stage_tid_invalidate(st);
	for (int i = 0; i < st->ndels; i++)
	{
		const uint64 *at = bsearch(&st->dels[i].tid, c.dead, c.ndead, sizeof(uint64), sift_stage_addr_cmp);
		const uint64 *succ = st->dels[i].is_update ? bsearch(&st->dels[i].succ_tid, c.dead, c.ndead, sizeof(uint64), sift_stage_addr_cmp) : NULL;

		if (c.hit[at - c.dead])
			continue;
		st->dels[i].is_update = st->dels[i].is_update && (succ == NULL || !c.hit[succ - c.dead]);
		st->dels[kept++] = st->dels[i];
	}
	st->ndels = kept;
	pfree(c.dead);
	pfree(c.hit);
}

/* The rows of the buffers again by the partitions of the manifest as it is now (a split or a merge changed it since they were routed), one old buffer at a time: it is freed once its rows are in the new ones, so the rows are never held three times */
static void
reroute(Relation rel, SiftTxnStage *st, const SiftManifestRead *now)
{
	SiftStagePart * volatile old = st->parts;
	int volatile nold = st->nparts;
	MemoryContext prev;

	st->parts = NULL;
	st->nparts = 0;
	st->cap_parts = 0;
	sift_stage_reset_parts(st);
	prev = MemoryContextSwitchTo(st->cx);
	pfree(st->routing.entries);
	st->routing = *now;
	st->routing.entries = memcpy(palloc(now->n * sizeof(SiftPartitionEntry)), now->entries, now->n * sizeof(SiftPartitionEntry));
	MemoryContextSwitchTo(prev);
	PG_TRY();
	{
		for (int i = 0; i < nold; i++)
		{
			SiftRowBuf *from = old[i].rb;

			for (int r = 0; r < from->n; r++)
			{
				SiftStagePart *p = sift_stage_part_get(st, &now->entries[sift_stage_route(now, from->keys[r])]);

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
flush_parts(Relation rel, SiftTxnStage *st, const SiftManifestRead *now, DelRun *runs, int nruns, FlushedPart **flushed, int *nflushed, int *cap)
{
	for (int i = 0; i < st->nparts; i++)
	{
		SiftStagePart *p = &st->parts[i];

		CHECK_FOR_INTERRUPTS();
		if (p->rb->n == 0)
			continue;
		if (flush_part(rel, st, p, run_of(runs, nruns, now, p), key_hi_of(now, sift_stage_route(now, p->key_lo))) == SIFT_L0_MOVED)
			return false;
		note_flushed_part(flushed, nflushed, cap, p);
		sift_stage_renew_part(st, p);
	}
	return true;
}

static void
write_stage(Relation rel, SiftTxnStage *st, bool at_end)
{
	MemoryContext old_cx = CurrentMemoryContext;
	SiftManifestRead now;
	DelRun * volatile runs = NULL;
	int volatile nruns = 0;
	FlushedPart *flushed = NULL;
	int			nflushed = 0,
				cap = 0;

	if (st->nparts == 0)
		return;
	if (at_end)
	{
		cancel_staged(st);
		for (int i = 0; i < st->nparts; i++)
			top_xid_rows(st->parts[i].rb);
		sort_deletes((DelSet) {.v = st->dels,.n = st->ndels});
		st->dels_disordered = true;
	}
	PG_TRY();
	{
		for (int tries = 0;; tries++)
		{
			now = tries == 0 ? st->routing : sift_plan_cache_directory(rel);
			if (now.version != st->routing.version && !sift_manifest_same_topology(&now, &st->routing))
				reroute(rel, st, &now);
			nruns = 0;
			runs = at_end ? del_runs(&(DelSet) {.v = st->dels,.n = st->ndels}, &now, (int *) &nruns) : NULL;
			if (flush_parts(rel, st, &now, runs, nruns, &flushed, &nflushed, &cap))
				break;
			if (tries + 1 == SIFT_STAGE_ROUTE_TRIES)
				retries_exhausted(rel);
			if (at_end)
				drop_done_deletes(st, runs, nruns);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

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
		drop_done_deletes(st, runs, nruns);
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
