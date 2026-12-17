/*
 * col/f2/l0/href_fetch.c - the references of a slab resolved against the heap (col/f2/l0/href_fetch.h).
 */
#include "core/host.h"

#include "col/f2/l0/href_fetch.h"

#ifndef SIFT_HREF_STANDALONE
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "executor/executor.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/read_stream.h"
#include "utils/combocid.h"
#include "utils/snapmgr.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/vacuum/run.h"
#include "core/damage.h"
#include "core/f2/manifest/manifest.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/compat.h"
#endif

/* ---- sorting, filtering and resolving: no server ---- */

static inline uint64
ref_addr(const SiftL0HeapRef *r)
{
	return ((uint64) ItemPointerGetBlockNumberNoCheck(&r->ctid) << 16) | ItemPointerGetOffsetNumberNoCheck(&r->ctid);
}

static int
ref_cmp(const void *a, const void *b)
{
	const SiftL0HeapRef *x = a,
			   *y = b;
	uint64		ax = ref_addr(x),
				ay = ref_addr(y);

	if (ax != ay)
		return ax < ay ? -1 : 1;
	if (x->xmin == y->xmin)
		return 0;
	return TransactionIdPrecedes(x->xmin, y->xmin) ? -1 : 1;
}

uint32
sift_href_sort_dedup(SiftL0HeapRef *refs, uint32 n)
{
	uint32		k = 0;

	qsort(refs, n, sizeof(SiftL0HeapRef), ref_cmp);
	for (uint32 i = 0; i < n; i++)
		if (k == 0 || ref_addr(&refs[k - 1]) != ref_addr(&refs[i]))
			refs[k++] = refs[i];
	return k;
}

uint32
sift_href_unique_blocks(const SiftL0HeapRef *refs, uint32 n, BlockNumber *out)
{
	uint32		k = 0;

	for (uint32 i = 0; i < n; i++)
	{
		BlockNumber b = ItemPointerGetBlockNumberNoCheck(&refs[i].ctid);

		if (k == 0 || out[k - 1] != b)
			out[k++] = b;
	}
	return k;
}

uint32
sift_href_prefilter(SiftL0HeapRef *refs, uint32 n, const SiftHrefVis *vis, bool drop_unseen)
{
	uint32		k = 0;

	for (uint32 i = 0; i < n; i++)
	{
		bool		keep = true;

		if (TransactionIdIsNormal(refs[i].xmin))
		{
			SiftXidStatus st = vis->xid_status(vis->ctx, refs[i].xmin);

			keep = st != SIFT_XSTAT_ABORTED && !(drop_unseen && st == SIFT_XSTAT_NOT_SEEN);
		}
		if (keep && vis->pend_deleted != NULL && vis->pend_deleted(vis->ctx, &refs[i]))
			keep = false;
		if (keep)
			refs[k++] = refs[i];
	}
	return k;
}

uint32
sift_href_resolve(const SiftL0HeapRef *refs, uint32 n, const SiftHrefHeap *heap)
{
	uint32		hits = 0;

	for (uint32 i = 0; i < n; i++)
	{
		SiftHrefTuple t = {0};

		if (!heap->fetch(heap->ctx, &refs[i], &t))
			continue;
		heap->hit(heap->ctx, &refs[i], t.frozen ? FrozenTransactionId : refs[i].xmin, heap->is_current(heap->ctx, refs[i].xmin) ? t.cmin : 0);
		hits++;
	}
	return hits;
}

#ifndef SIFT_HREF_STANDALONE

/* ---- the heap: a read stream of the blocks, the index fetch of the table access method, the columns of the index formed from each tuple ---- */

typedef struct HrefCursor
{
	Relation	heap;
	Relation	index;
	Snapshot	snap;
	SnapshotData nonvac;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
	IndexInfo  *iinfo;
	EState	   *estate;
	Datum	   *values;
	bool	   *isnull;
	BlockNumber *blks;
	uint32		nblks;
	uint32		bpos;
	ReadStream *stream;
	Buffer		held;
	bool		is_heap;
	HeapTupleData htup;
	SiftF2Rel  *f;
	MemoryContext rowcxt;
	SiftCell   *cells;
	SiftCell  **elem;
	SiftRowBuf *rb;
	bool		want_att[INDEX_MAX_KEYS];
	bool		pruned;
} HrefCursor;

#define SIFT_HREF_STREAM_MIN_BLOCKS	4

static BlockNumber
next_block(ReadStream *stream, void *arg, void *per_buffer)
{
	HrefCursor *c = arg;

	return c->bpos < c->nblks ? c->blks[c->bpos++] : InvalidBlockNumber;
}

/* The block of the reference is in shared buffers and pinned once per unique block across sorted refs */
static void
pin_block(HrefCursor *c, BlockNumber blk)
{
	if (BufferIsValid(c->held) && BufferGetBlockNumber(c->held) == blk)
		return;
	if (c->stream != NULL)
	{
		while (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != blk)
		{
			if (BufferIsValid(c->held))
				ReleaseBuffer(c->held);
			c->held = read_stream_next_buffer(c->stream, NULL);
			if (!BufferIsValid(c->held))
				SIFT_INVARIANT(false, "the read stream of the heap blocks ended before the references did");
		}
	}
	else
		c->held = ReleaseAndReadBuffer(c->held, c->heap, blk);
}

static bool
cursor_fetch(void *ctx, const SiftL0HeapRef *ref, SiftHrefTuple *out)
{
	HrefCursor *c = ctx;
	ItemPointerData tid = ref->ctid;
	bool		call_again = false,
				all_dead = false,
				shouldFree;
	HeapTuple	htup;

	if (c->is_heap)
	{
		bool		found;
		TransactionId tup_xmin = InvalidTransactionId;

		pin_block(c, ItemPointerGetBlockNumber(&tid));
		LockBuffer(c->held, BUFFER_LOCK_SHARE);
		found = heap_hot_search_buffer(&tid, c->heap, c->held, c->snap, &c->htup, &all_dead, true);
		if (found)
		{
			out->frozen = HeapTupleHeaderXminFrozen(c->htup.t_data);
			out->cmin = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(c->htup.t_data))
				? HeapTupleHeaderGetCmin(c->htup.t_data) : 0;
			tup_xmin = HeapTupleHeaderGetXmin(c->htup.t_data);
		}
		LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
		if (!found)
			return false;
		if (IsMVCCSnapshot(c->snap))
			PredicateLockTID(c->heap, &c->htup.t_self, c->snap, tup_xmin);
		ExecStoreBufferHeapTuple(&c->htup, c->slot, c->held);
		return true;
	}
	if (!table_index_fetch_tuple(c->fetch, &tid, c->snap, c->slot, &call_again, &all_dead))
		return false;
	htup = ExecFetchSlotHeapTuple(c->slot, false, &shouldFree);
	out->frozen = HeapTupleHeaderXminFrozen(htup->t_data);
	out->cmin = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(htup->t_data)) ? HeapTupleHeaderGetCmin(htup->t_data) : 0;
	if (shouldFree)
		heap_freetuple(htup);
	return true;
}

static bool
cursor_is_current(void *ctx, TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid);
}

static void
cursor_form_datum(HrefCursor *c)
{
	IndexInfo  *indexInfo = c->iinfo;
	TupleTableSlot *slot = c->slot;
	EState	   *estate = c->estate;
	ExprContext *econtext = GetPerTupleExprContext(estate);
	ListCell   *indexpr_item;

	if (!c->pruned)
	{
		FormIndexDatum(indexInfo, slot, estate, c->values, c->isnull);
		return;
	}
	if (indexInfo->ii_Expressions != NIL && indexInfo->ii_ExpressionsState == NIL)
		indexInfo->ii_ExpressionsState = ExecPrepareExprList(indexInfo->ii_Expressions, estate);
	indexpr_item = list_head(indexInfo->ii_ExpressionsState);
	for (int i = 0; i < indexInfo->ii_NumIndexAttrs; i++)
	{
		int			keycol = indexInfo->ii_IndexAttrNumbers[i];

		if (keycol == 0)
		{
			ExprState  *exprstate = (ExprState *) lfirst(indexpr_item);

			indexpr_item = lnext(indexInfo->ii_ExpressionsState, indexpr_item);
			if (!c->want_att[i])
			{
				c->values[i] = (Datum) 0;
				c->isnull[i] = true;
				continue;
			}
			c->values[i] = ExecEvalExpr(exprstate, econtext, &c->isnull[i]);
		}
		else if (!c->want_att[i])
		{
			c->values[i] = (Datum) 0;
			c->isnull[i] = true;
		}
		else
			c->values[i] = slot_getattr(slot, keycol, &c->isnull[i]);
	}
}

static void
cursor_project(HrefCursor *c, const ItemPointerData *tid, TransactionId xmin, uint32 cmin, SubTransactionId sub, const uint8 *staged_key)
{
	uint8		key[SIFT_BOUND_BYTES];
	MemoryContext old;

	GetPerTupleExprContext(c->estate)->ecxt_scantuple = c->slot;
	cursor_form_datum(c);
	memset(c->cells, 0, c->f->ncols * sizeof(SiftCell));
	memset(c->elem, 0, c->f->ncols * sizeof(SiftCell *));
	if (staged_key != NULL)
		sift_f2_write_row(c->index, c->f, c->rowcxt, tid, c->values, c->isnull, c->cells, c->elem, NULL);
	else
		sift_f2_row(c->index, c->f, c->rowcxt, tid, c->values, c->isnull, c->cells, c->elem, key);
	old = MemoryContextSwitchTo(c->rb->cx);
	sift_rowbuf_add(c->rb, sift_f2_tid(tid), xmin, cmin, sub, staged_key != NULL ? staged_key : key, c->cells, (const SiftCell *const *) c->elem);
	MemoryContextSwitchTo(old);
	MemoryContextReset(c->rowcxt);
	ResetExprContext(GetPerTupleExprContext(c->estate));
}

static void
cursor_hit(void *ctx, const SiftL0HeapRef *ref, TransactionId xmin, uint32 cmin)
{
	cursor_project(ctx, &ref->ctid, xmin, cmin, InvalidSubTransactionId, NULL);
}

static HrefCursor *
cursor_open(Relation index, Snapshot snap, const SiftL0HeapRef *refs, uint32 n, SiftRowBuf *rb, const bool *want_cols)
{
	HrefCursor *c = palloc0(sizeof(HrefCursor));

	c->index = index;
	c->heap = table_open(index->rd_index->indrelid, AccessShareLock);
	if (snap != NULL)
		c->snap = snap;
	else
	{
		InitNonVacuumableSnapshot(c->nonvac, GlobalVisTestFor(c->heap));
		c->snap = &c->nonvac;
	}
	c->slot = table_slot_create(c->heap, NULL);
	c->iinfo = BuildIndexInfo(index);
	c->estate = CreateExecutorState();
	c->values = palloc(index->rd_index->indnatts * sizeof(Datum));
	c->isnull = palloc(index->rd_index->indnatts * sizeof(bool));
	c->f = sift_f2_rel(index);
	c->rowcxt = sift_col_rel_rowcxt(sift_col_rel(index));
	c->cells = palloc0(c->f->ncols * sizeof(SiftCell));
	c->elem = palloc0(c->f->ncols * sizeof(SiftCell *));
	c->rb = rb;
	c->held = InvalidBuffer;
	c->is_heap = c->heap->rd_rel->relam == HEAP_TABLE_AM_OID;
	if (want_cols != NULL)
	{
		const SiftColSchema *schema = sift_col_rel(index)->schema;
		const int	natts = index->rd_index->indnatts;
		bool		all = true;

		for (int col = 0; col < c->f->ncols; col++)
			if (want_cols[col])
			{
				const int	attno = schema->cols[col].attno;

				if (attno >= 1 && attno <= natts)
					c->want_att[attno - 1] = true;
			}
		for (int a = 0; a < natts; a++)
			if (!c->want_att[a])
			{
				all = false;
				break;
			}
		c->pruned = !all;
	}
	if (refs != NULL)
	{
		if (c->is_heap)
		{
			c->blks = palloc(n * sizeof(BlockNumber));
			c->nblks = sift_href_unique_blocks(refs, n, c->blks);
			if (c->nblks >= SIFT_HREF_STREAM_MIN_BLOCKS)
				c->stream = read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, c->heap, MAIN_FORKNUM, next_block, c, 0);
		}
		else
			c->fetch = sift_table_index_fetch_begin(c->heap);
	}
	return c;
}

static void
cursor_close(HrefCursor *c)
{
	ExecDropSingleTupleTableSlot(c->slot);
	if (BufferIsValid(c->held))
		ReleaseBuffer(c->held);
	if (c->stream != NULL)
		read_stream_end(c->stream);
	if (c->blks != NULL)
		pfree(c->blks);
	if (c->fetch != NULL)
		table_index_fetch_end(c->fetch);
	FreeExecutorState(c->estate);
	table_close(c->heap, AccessShareLock);
	pfree(c);
}

/* An in-flight insert protects its heap version and TOAST. Read the exact version even after an UPDATE, and skip heap-aborted speculative inserts. */
static bool
cursor_stage_tuple(HrefCursor *c, ItemPointer tid)
{
	bool		should_free;
	HeapTuple	tuple;
	bool		ours;

	if (!table_tuple_fetch_row_version(c->heap, tid, SnapshotAny, c->slot))
		return false;
	tuple = ExecFetchSlotHeapTuple(c->slot, false, &should_free);
	ours = !HeapTupleHeaderXminInvalid(tuple->t_data) && TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(tuple->t_data));
	if (should_free)
		heap_freetuple(tuple);
	return ours;
}

void
sift_href_stage_values(Relation index, SiftRowBuf *rb, const SiftRowBuf *staged, int *next, uint64 budget)
{
	HrefCursor *c = cursor_open(index, SnapshotAny, NULL, 0, rb, NULL);
	bool		pushed = !ActiveSnapshotSet();

	if (pushed)
		PushActiveSnapshot(GetTransactionSnapshot());
	for (; *next < staged->n && rb->mem_bytes < budget; (*next)++)
	{
		int			r = *next;
		ItemPointerData tid;

		CHECK_FOR_INTERRUPTS();
		sift_f2_tid_set(&tid, staged->tid[r]);
		if (cursor_stage_tuple(c, &tid))
			cursor_project(c, &tid, staged->xmin[r], staged->cmin[r], staged->subxid[r], staged->keys[r]);
	}
	cursor_close(c);
	if (pushed)
		PopActiveSnapshot();
}

/* ---- the fate of an inserter and the pending deletes a reader sees ---- */

typedef struct VisCtx
{
	SiftXidCache xc;
	SiftXidHorizonCache hc;
	bool		snapshot;
	const SiftPendDelIndex *px;
} VisCtx;

static SiftXidStatus
vis_status(void *ctx, TransactionId xid)
{
	VisCtx	   *v = ctx;

	if (v->snapshot)
		return sift_xid_cache_status(&v->xc, xid);
	return sift_xid_horizon_status(&v->hc, xid) == SIFT_H_ABORTED ? SIFT_XSTAT_ABORTED : SIFT_XSTAT_COMMITTED;
}

static bool
vis_pend_deleted(void *ctx, const SiftL0HeapRef *ref)
{
	const SiftPendDelIndex *px = ((VisCtx *) ctx)->px;

	return px != NULL && sift_pdel_idx_has(px, sift_f2_tid(&ref->ctid));
}

void
sift_href_rows(Relation index, Snapshot snap, const SiftPendDelIndex *px, SiftL0HeapRef *refs, uint32 n, SiftRowBuf *rb, const bool *want_cols)
{
	bool		mvcc = snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC;	/* a dirty snapshot sees the rows of a running transaction: only an aborted one's are dropped, as for a flush */
	VisCtx		vc = {.snapshot = mvcc,.px = px};
	SiftHrefVis vis = {.ctx = &vc,.xid_status = vis_status,.pend_deleted = vis_pend_deleted};
	HrefCursor *c;
	SiftHrefHeap heap;
	bool		pushed;

	if (mvcc)
		sift_xid_cache_init(&vc.xc, snap);
	else
		sift_xid_horizon_init(&vc.hc, InvalidFullTransactionId);
	if (snap == NULL && px != NULL)
		rb->dropped_refs = true;
	n = sift_href_prefilter(refs, n, &vis, mvcc);
	n = sift_href_sort_dedup(refs, n);
	if (n == 0)
		return;
	/* Detoast reads the active snapshot, and that snapshot's xmin stops VACUUM from reclaiming the toast.
	 * A parallel worker already has the leader's snapshot; taking the first one here is refused. */
	pushed = !ActiveSnapshotSet() && (!IsInParallelMode() || FirstSnapshotSet);
	if (pushed)
		PushActiveSnapshot(GetTransactionSnapshot());
	c = cursor_open(index, snap, refs, n, rb, want_cols);
	heap = (SiftHrefHeap) {.ctx = c,.fetch = cursor_fetch,.is_current = cursor_is_current,.hit = cursor_hit};
	if (sift_href_resolve(refs, n, &heap) < n && snap == NULL)
		rb->dropped_refs = true;
	cursor_close(c);
	if (pushed)
		PopActiveSnapshot();
}

/* ---- the chain on buffers ---- */

static SiftL0HeapRef *
read_chain(Relation rel, uint64 part_id, BlockNumber tail, uint32 *n, BlockNumber **pages, uint32 *npages)
{
	SiftHrefIo	h;
	const char *why;
	BlockNumber bad = InvalidBlockNumber;
	SiftL0HeapRef *refs;

	sift_href_io_init(&h, rel, (uint32) part_id);
	refs = sift_l0_href_chain_read(&h.io, tail, n, pages, npages, &why, &bad);
	if (refs == NULL)
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged: %s.", bad, (uint32) part_id, why);
	return refs;
}

SiftL0HeapRef *
sift_l0_href_refs(Relation rel, uint64 part_id, BlockNumber tail, uint32 *n)
{
	return read_chain(rel, part_id, tail, n, NULL, NULL);
}

bool
sift_l0_slab_is_href(Relation rel, uint64 part_id, BlockNumber blk)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	const char *pg = (const char *) BufferGetPage(buf);
	bool		href = sift_l0_page_is_dir(pg) ? (SIFT_L0_DIR(pg)->dir_flags & SIFT_L0_DIR_HEAPREF) != 0 :
		(SIFT_L0_SL(pg)->flags & SIFT_L0_SLAB_HEAPREF) != 0;

	UnlockReleaseBuffer(buf);
	return href;
}

uint32
sift_l0_href_chain_rows(Relation rel, uint64 part_id, BlockNumber tail)
{
	Buffer		buf;
	uint32		rows;

	if (sift_l0_slab_is_dir(rel, part_id, tail))
		return (uint32) sift_l0_dir_rows(rel, part_id, tail);
	buf = sift_blk_read(rel, tail, BUFFER_LOCK_SHARE);
	rows = ((const SiftL0SlabPageData *) SiftPageGetData(BufferGetPage(buf)))->chain_rows;

	sift_page_expect(rel, BufferGetPage(buf), tail, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
	UnlockReleaseBuffer(buf);
	return rows;
}

void
sift_l0_href_read(Relation rel, uint64 part_id, BlockNumber tail, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, const SiftPendDelIndex *px,
				  const bool *want_cols, BlockNumber **pages, int *npages)
{
	uint32		n,
				np;
	SiftL0HeapRef *refs;

	if (rel->rd_index == NULL)
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is marked as references to a heap, which a table does not have.", tail, (uint32) part_id);
	refs = read_chain(rel, part_id, tail, &n, pages, &np);
	if (npages != NULL)
		*npages = np;
	sift_href_rows(rel, snap, px, refs, n, rb, want_cols);
	pfree(refs);
}

void
sift_l0_slab_request_flush_ex(Relation rel, uint64 part_id, const uint8 *key_lo, bool wake_backoff)
{
	(void) (wake_backoff ? sift_f2_maint_wake : sift_f2_maint_request)(rel, SIFT_MK_SLAB_FLUSH, part_id, key_lo);
}

void
sift_l0_slab_request_flush(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	sift_l0_slab_request_flush_ex(rel, part_id, key_lo, false);
}

#endif							/* !SIFT_HREF_STANDALONE */
