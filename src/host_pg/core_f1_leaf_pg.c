/*
 * src/host_pg/core_f1_leaf_pg.c - Throwing PG leaf ops for Format 1 (SIFT_HOST_TRY).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/generic_xlog.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/rmgr.h"
#include "access/table.h"
#include "access/xloginsert.h"
#include "catalog/pg_class.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "commands/defrem.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "postmaster/autovacuum.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/syscache.h"

#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/scan/int.h"
#undef corrupt
#include "col/f1/seg/int.h"
#include "col/f1/store_ops.h"
#include "col/pg.h"
#include "col/scope/ffi.h"
#include "core/alloc_simd.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/damage.h"
#include "core/f1/lane.h"
#undef corrupt
#include "core/f1/store/int.h"
#include "core/maint/int.h"
#include "core/memtrack.h"
#include "core/sql/inspect_ops.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"
#include "table/ffi.h"
#include "table/f1/ffi.h"
#include "storage/lmgr.h"

typedef struct HotLink
{
	uint64		succ;
	uint64		pred;
} HotLink;

typedef struct TombSyncBatchScope
{
	MemoryContext bcx;
	SiftMemTracker mt;
} TombSyncBatchScope;

extern int	sift_rs_f1_edit_regions(const uint8 *page, const uint8 *before, size_t headlen, uint16 old_lower, uint16 new_lower, size_t extra_off, size_t extra_len, const uint8 *extra, uint16 (*frag_out)[2]);
extern uint64 sift_rs_f1_dirchain_memo_oldest(void);
extern SiftStatus sift_rs_unit_allvisible_vm(ColUnit *cu, const uint64 **out, SiftErrBuf *err);
void		sift_r3_seg_note_corrupt_rel(const SiftColSegment *seg);
extern SiftStatus sift_cpg_src_vet_call(SiftF1Src *s, uint64 *bits, SiftErrBuf *eb);
extern SiftStatus sift_cpg_src_bridge_probe(SiftF1Src *s, const uint64 *tag, const uint64 *live, int n, int *kept_out, SiftErrBuf *eb);

static bool
f1_unit_clean(ColUnit *cu)
{
	if (!cu->clean_ready)
	{
		const uint64 *av = NULL;

		SIFT_RS_CALL(false, sift_rs_unit_allvisible_vm(cu, &av, &_sift_eb));
		SIFT_COL_JITTER();
		cu->clean = !sift_cseg_dirty(cu->seg, cu->u);
		cu->clean_ready = true;
	}
	return cu->clean;
}

void
sift_r3_seg_note_corrupt_rel(const SiftColSegment *seg)
{
	if (sift_ffi_top != NULL && sift_ffi_top->rel == NULL && seg != NULL)
		sift_ffi_top->rel = seg->index;
}

SiftStatus
sift_cpg_src_vet_call(SiftF1Src *s, uint64 *bits, SiftErrBuf *eb)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, st)
	{
		s->rd->vet(s->src, &s->unit, bits);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_cpg_src_bridge_probe(SiftF1Src *s, const uint64 *tag, const uint64 *live, int n, int *kept_out, SiftErrBuf *eb)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, st)
	{
		uint64		root[SIFT_VEC_LEN];

		*kept_out = sift_tidbridge_probe_vec(s->bridge, sift_tomb_hot_roots(s->hot, tag, n, root), live, n, s->kept, s->score);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern bool sift_rs_f1_dirchain_memo_evict(void);
extern uint64 sift_rs_f1_dir_memo_oldest(void);
extern bool sift_rs_f1_dir_memo_evict(void);
extern void sift_rs_dirpart_set_cur(SiftDirParts *e);
extern int64 sift_rs_f1_pg_cb(uint32 id, void *p0, void *p1, void *p2, int64 i0, bool b0);
extern double sift_rs_f1_tbl_cost_cb(uint32 id, double a, double b, double c, double d, double e, double f, bool flag);
extern PGDLLEXPORT Datum sift_col_index_choices(PG_FUNCTION_ARGS);
extern const SiftColJournalOps sift_f1_journal_ops;

extern void sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen);

static void
tomb_close_runs(void *arg)
{
	SiftTombLog *t = arg;

	sift_srun_reset(&t->spilled);
	sift_srun_reset(&t->hotspilled);
}

#define F1_STEP_TRAMP(fn, id) static void fn(Relation r, SiftWriteTarget *wt, const void *a) { sift_rs_f1_pg_cb((id), r, wt, (void *) a, 0, false); }
F1_STEP_TRAMP(space_move_tramp, 0)
F1_STEP_TRAMP(space_shift_tramp, 1)
F1_STEP_TRAMP(space_shrink_tramp, 2)
F1_STEP_TRAMP(space_chain_tramp, 3)

/* ---- Throwing flat PG leaf ops ---- */

SIFT_PG_LEAF(sift_store_pg_interrupts, (SiftErrBuf *err)) {
	CHECK_FOR_INTERRUPTS();
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_blocks, (uint32 *arg_n0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_n0) = RelationGetNumberOfBlocks((Relation) arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_buffer, (void *arg_p0, uint32 arg_n0, int64 arg_i1, int64 *arg_i0, uint32 arg_n1, bool *arg_b0, void **arg_p1, uint32 *arg_n2, SiftErrBuf *err)) {
	Relation	rel = (Relation) arg_p0;
	BlockNumber blk = arg_n0;
	Buffer		b = blk == InvalidBlockNumber ? (Buffer) arg_i1
		: (*arg_i0) == 0 ? ReadBuffer(rel, blk)
		: (*arg_i0) == 1 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, sift_maint_ring)
		: (*arg_i0) == 2 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_ZERO_AND_LOCK, sift_maint_ring)
		: (*arg_i0) == 3 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, NULL)
		: ReleaseAndReadBuffer((Buffer) arg_i1, rel, blk);

	if (arg_n1 == 1)
		LockBuffer(b, BUFFER_LOCK_SHARE);
	else if (arg_n1 == 2)
		LockBuffer(b, BUFFER_LOCK_EXCLUSIVE);
	else if (arg_n1 == 3)
		(*arg_b0) = ConditionalLockBuffer(b);
	(*arg_i0) = (int64) b;
	(*arg_p1) = BufferGetPage(b);
	(*arg_n2) = BufferGetBlockNumber(b);
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_wal, (uint32 arg_n0, void **arg_p1, void *arg_p0, void **arg_p2, int64 *arg_i0,
								 int64 arg_i1, bool *arg_b0, uint64 arg_u0, uint32 arg_n1, bool arg_b1,
								 int64 arg_i2, uint32 arg_n2, uint64 arg_u1, SiftErrBuf *err))
{
	if (arg_n0 == 0)
		*(SiftXlog *) (*arg_p1) = sift_xlog_start((Relation) arg_p0);
	else if (arg_n0 == 1)
		(*arg_p2) = sift_xlog_register((SiftXlog *) (*arg_p1), (Buffer) (*arg_i0), (int) arg_i1);
	else if (arg_n0 == 2)
		sift_xlog_finish((SiftXlog *) (*arg_p1));
	else if (arg_n0 == 3)
		sift_xlog_abort((SiftXlog *) (*arg_p1));
	else if (arg_n0 == 4)
		sift_log_pages((Relation) arg_p0, (Buffer *) (*arg_p1), (Page *) (*arg_p2), (int) (*arg_i0));
	else if (arg_n0 == 5)
		XLogFlush((*arg_b0) ? (XLogRecPtr) arg_u0 : GetXLogInsertEndRecPtr());
	else if (arg_n0 == 6)
	{
		Buffer		b = sift_extend_zeroed_to((Relation) arg_p0, arg_n1);

		(*arg_i0) = (int64) b;
		(*arg_p1) = BufferGetPage(b);
	}
	else if (arg_n0 == 7)
	{
		Relation	rel = (Relation) arg_p0;
		SharedInvalidationMessage m = {.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(rel)}};

		if (!arg_b1)
		{
			if ((*arg_b0))
				SIFT_SPACE_TEST_POINT(3);
			RelationTruncate(rel, arg_n1);
		}
		SendSharedInvalidMessages(&m, 1);
		LocalExecuteInvalidationMessage(&m);
	}
	else if (arg_n0 == 8)
	{
		SiftPageEdit ed[3];
		char		cb[BLCKSZ];
		char		hb_b[BLCKSZ];
		Buffer		cur = (Buffer) (*arg_i0);
		Buffer		nb = (Buffer) arg_i1;
		Buffer		hb = (Buffer) arg_i2;
		SiftWbufHeaderData *hd = SiftLaneHdr(BufferGetPage(hb));
		SiftLaneFill fill = (SiftLaneFill) (*arg_p1);

		sift_f1_page_edit_begin_raw(&ed[0], cur, cb, ((PageHeader) BufferGetPage(cur))->pd_lower);
		sift_page_edit_begin(&ed[1], nb, SIFT_PAGE_DATA_OFFSET);
		sift_f1_page_edit_begin_raw(&ed[2], hb, hb_b, ((PageHeader) BufferGetPage(hb))->pd_lower);
		SiftLaneHead(ed[0].page)->next = BufferGetBlockNumber(nb);
		sift_lane_init_page(ed[1].page, (Size) arg_u0);
		hd->lanes[arg_n1].tail = BufferGetBlockNumber(nb);
		hd->lanes[arg_n1].npages++;
		(*arg_b0) = sift_lane_npages(hd) >= arg_n2;
		if (fill != NULL)
			fill(ed[0].page, ed[1].page, ed[2].page, (*arg_p2));
		sift_page_edit_end((Relation) arg_p0, ed, 3);
	}
	else if (arg_n0 == 9)
	{
		SiftPageEdit ed;

		sift_page_edit_begin(&ed, (Buffer) (*arg_i0), SIFT_PAGE_DATA_OFFSET);
		sift_page_edit_extra(&ed, (Size) arg_u0, (Size) arg_u1);
		memcpy((char *) ed.page + arg_u0, (*arg_p1), (Size) arg_u1);
		sift_page_edit_end((Relation) arg_p0, &ed, 1);
	}
	else if (arg_n0 == 10)
	{
		SiftPageEdit ed[2];

		sift_tomb_edit((const SiftTombAppend *) (*arg_p1), (const SiftTomb *) (*arg_p2), ed);
		sift_page_edit_end((Relation) arg_p0, ed, 2);
	}
}
SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_lock, (uint32 *arg_n0, void *arg_p0, uint32 *arg_n1, bool arg_b0, bool *arg_b1, int64 arg_i0, uint32 arg_n2, uint32 arg_n3, uint64 *arg_u0, void **arg_p1, SiftErrBuf *err)) {
	if ((*arg_n0) == 0)
		LockPage((Relation) arg_p0, (*arg_n1), arg_b0 ? ExclusiveLock : ShareLock);
	else if ((*arg_n0) == 1)
		(*arg_b1) = ConditionalLockPage((Relation) arg_p0, (*arg_n1), arg_b0 ? ExclusiveLock : ShareLock);
	else if ((*arg_n0) == 2)
		(*arg_b1) = ConditionalLockRelation((Relation) arg_p0, (LOCKMODE) arg_i0);
	else if ((*arg_n0) == 3)
		(*arg_b1) = ConditionalLockRelationOid((Oid) (*arg_n1), (LOCKMODE) arg_i0);
	else if ((*arg_n0) == 4)
		sift_wait(SIFT_WAIT_TAIL_LOCK, (int) arg_i0);
	else if ((*arg_n0) == 5)
		(*arg_n1) = sift_wt_reserve((SiftWriteTarget *) arg_p0, arg_n2);
	else if ((*arg_n0) == 6)
		(*arg_n1) = sift_wt_reserve_below((SiftWriteTarget *) arg_p0, arg_n2, arg_n3, (BlockNumber) (*arg_u0), &(*arg_n0));
	else if ((*arg_n0) == 7)
		sift_wt_release((SiftWriteTarget *) arg_p0, &(SiftExtent) {(*arg_n1), arg_n2}, 1);
	else if ((*arg_n0) == 8)
		sift_wt_put_page((SiftWriteTarget *) arg_p0, (*arg_n1), (Page) (*arg_p1));
	else if ((*arg_n0) == 9)
		sift_wt_finish((SiftWriteTarget *) arg_p0);
	else if ((*arg_n0) == 10)
		sift_wt_publish((SiftWriteTarget *) arg_p0, (const SiftDirChange *) (*arg_p1));
	else if ((*arg_n0) == 11)
		(*arg_p1) = sift_wt_begin((Relation) arg_p0, (SiftWriteMode) (*arg_n1));
	else if ((*arg_n0) == 12)
		(*arg_u0) = U64FromFullTransactionId(sift_horizon((Relation) arg_p0));
	else if ((*arg_n0) == 13)
		(void) sift_wal_snapshot_conflict((Relation) arg_p0, (*arg_n1), FullTransactionIdFromU64((*arg_u0)));
	else if ((*arg_n0) == 14)
		(*arg_u0) = U64FromFullTransactionId(GetTopFullTransactionId());
	else if ((*arg_n0) == 15)
		sift_spool_rewind((SiftSpool *) arg_p0);
	else if ((*arg_n0) == 16)
		sift_spool_read((SiftSpool *) arg_p0, (*arg_p1), (Size) (*arg_u0));
} SIFT_PG_END

SIFT_PG_LEAF(sift_store_pg_tomb, (uint32 arg_n0, void **arg_p0, void **arg_p1, uint64 *arg_u0, uint64 arg_u1, uint32 *arg_n1, SiftErrBuf *err)) {
	if (arg_n0 == 0)
	{
		void	  **slot = (void **) (*arg_p0);

		if (*slot == NULL)
		{
			HASHCTL		ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(HotLink), .hcxt = (MemoryContext) (*arg_p1)};

			*slot = hash_create("sift_table chain members", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		}
		((HotLink *) hash_search((HTAB *) *slot, &(*arg_u0), HASH_ENTER, NULL))->pred = arg_u1;
	}
	else if (arg_n0 == 1)
	{
		HTAB	   *hm = (HTAB *) (*arg_p0);
		HASH_SEQ_STATUS sc;
		HotLink    *l;
		uint32		n = 0;
		HotLink    *links = palloc(hash_get_num_entries(hm) * sizeof(HotLink));

		hash_seq_init(&sc, hm);
		while ((l = hash_seq_search(&sc)) != NULL)
			links[n++] = *l;
		hash_destroy(hm);
		(*arg_p1) = links;
		(*arg_n1) = n;
	}
	else if (arg_n0 == 2)
		(*arg_p1) = sift_regrow_to((MemoryContext) (*arg_p0), (*arg_p1), (Size) (*arg_u0));
	else if (arg_n0 == 3)
	{
		SiftTombLog *t = (SiftTombLog *) (*arg_p0);

		t->cleanup = (MemoryContextCallback) {.func = tomb_close_runs, .arg = t};
		MemoryContextRegisterResetCallback(t->cxt, &t->cleanup);
	}
	else if (arg_n0 == 4)
	{
		TombSyncBatchScope *sc = palloc0(sizeof(*sc));
		MemoryContext old = CurrentMemoryContext;

		sc->bcx = AllocSetContextCreate(CurrentMemoryContext, "sift tomb sync batch", ALLOCSET_SMALL_SIZES);
		sift_mem_init_sub(&sc->mt, "tomb_sync_batch", sc->bcx, true, (Size) ((*arg_u0) + 16 * 1024));
		MemoryContextSwitchTo(sc->bcx);
		(*arg_p1) = palloc((Size) (*arg_n1) * sizeof(SiftTomb));
		MemoryContextSwitchTo(old);
		(*arg_p0) = sc;
	}
	else if (arg_n0 == 5)
		(*arg_p1) = sift_regrow_to(((TombSyncBatchScope *) (*arg_p0))->bcx, (*arg_p1), sift_alloc_bytes((Size) (*arg_n1), sizeof(SiftTomb)));
	else if (arg_n0 == 6)
	{
#ifdef SIFT_TESTING
		sift_mem_assert_within(&((TombSyncBatchScope *) (*arg_p0))->mt);
#endif
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_transaction, (uint32 arg_n1, uint32 arg_n0, bool *arg_b0, bool *arg_b1, void *arg_p0, SiftErrBuf *err)) {
	TransactionId xid = (TransactionId) arg_n1;

	if (arg_n0 == 0)
	{
		if (!TransactionIdIsNormal(xid))
			(*arg_b0) = (*arg_b1) = TransactionIdIsValid(xid);
		else
		{
			LWLockAcquire(XactTruncationLock, LW_SHARED);
#ifdef SIFT_TESTING
			(*arg_b0) = !(sift_test_clog_horizon != 0 && TransactionIdPrecedes(xid, (TransactionId) sift_test_clog_horizon)) &&
				!TransactionIdPrecedes(xid, TransamVariables->oldestClogXid) && !TransactionIdFollowsOrEquals(xid, ReadNextTransactionId());
#else
			(*arg_b0) = !TransactionIdPrecedes(xid, TransamVariables->oldestClogXid) && !TransactionIdFollowsOrEquals(xid, ReadNextTransactionId());
#endif
			(*arg_b1) = (*arg_b0) && TransactionIdDidCommit(xid);
			LWLockRelease(XactTruncationLock);
		}
	}
	else if (arg_n0 == 1)
		(*arg_b0) = TransactionIdIsInProgress(xid);
	else if (arg_n0 == 2)
		(*arg_b0) = TransactionIdDidCommit(xid);
	else if (arg_n0 == 3)
		(*arg_b0) = sift_vis_removable_xid(((Snapshot) arg_p0)->vistest, xid);
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_callback, (uint32 arg_n0, bool *arg_b0, void *arg_p0, void *arg_p1, void *arg_p2, uint32 arg_n1, int64 *arg_i0, void *arg_p3, void *arg_p4, uint64 arg_u0, SiftErrBuf *err)) {
	if (arg_n0 == 0)
		(*arg_b0) = ((bool (*) (void *, Page)) arg_p0) (arg_p1, (Page) arg_p2);
	else if (arg_n0 == 1)
		((void (*) (void *, Page, BlockNumber)) arg_p0) (arg_p1, (Page) arg_p2, arg_n1);
	else if (arg_n0 == 2)
		(*arg_i0) = ((SiftLaneCollect) arg_p0) (arg_p1, (Page) arg_p2, (Size *) arg_p3, (ItemPointerData *) arg_p4);
	else if (arg_n0 == 3)
		(*arg_b0) = ((IndexBulkDeleteCallback) arg_p0) ((ItemPointerData *) arg_p1, arg_p2);
	else if (arg_n0 == 4)
		((SiftLaneFlag) arg_p0) ((Page) arg_p1, (Size) arg_u0);
	else if (arg_n0 == 5)
		(*arg_b0) = ((bool (*) (Relation, const SiftSegEntry *)) arg_p0) ((Relation) arg_p1, (const SiftSegEntry *) arg_p2);
	else if (arg_n0 == 6)
		(*arg_b0) = ((bool (*) (Relation)) arg_p0) ((Relation) arg_p1);
	else if (arg_n0 == 7)
		((SiftLaneLinkFill) arg_p0) ((Page) arg_p1, (Page) arg_p2, arg_p3);
	else if (arg_n0 == 8)
		(*arg_b0) = arg_n1 > 1 ? (!arg_p1 || ((SiftTombKeepDv) arg_p1) ((SiftTomb *) arg_p2, arg_n1, arg_p3)) : ((SiftTombKeep) arg_p0) ((SiftTomb *) arg_p2, arg_p3);
	else if (arg_n0 == 9)
		((SiftRelocatePage) arg_p0) ((Page) arg_p1, (const SiftRelocMap *) arg_p2);
	else if (arg_n0 == 10)
		(*arg_b0) = ((SiftMetaMutator) arg_p0) ((SiftMetaPageData *) arg_p1, arg_p2);
	else if (arg_n0 == 11)
		sift_dirpart_mutate((SiftDirParts *) arg_p0, (const SiftDirChange *) arg_p1, (SiftMetaPageData *) arg_p2, (SiftDirectoryData *) arg_p3, (Page) arg_p4);
	else if (arg_n0 == 12)
		(*arg_b0) = ((SiftFreeListVisit) arg_p0) (arg_n1, (const SiftFreeListData *) arg_p1, arg_p2);
	else if (arg_n0 == 13)
	{
		static const StepFn fns[4] = {space_move_tramp, space_shift_tramp, space_shrink_tramp, space_chain_tramp};

		(*arg_b0) = run_step((Relation) arg_p0, false, fns[arg_n1 & 3], arg_p1) == SIFT_STEP_DONE;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_report, (void *arg_p0, void **arg_p1, void *arg_p2, void *arg_p3, uint32 arg_n0, uint64 arg_u0, int64 arg_i0, uint32 arg_n1, SiftErrBuf *err)) {
	Relation	rel = (Relation) arg_p0;
	const char *m = (const char *) (*arg_p1);
	const char *d = (const char *) arg_p2;
	const char *h = (const char *) arg_p3;

	if (arg_n0 == 0)
		SIFT_DAMAGE_DATA(rel, errmsg("%s", m), d ? errdetail("%s", d) : 0);
	else if (arg_n0 == 1)
		SIFT_DAMAGE_INDEX(rel, errmsg("%s", m), d ? errdetail("%s", d) : 0, h ? errhint("%s", h) : 0);
	else if (arg_n0 == 2)
		SIFT_SEG_CORRUPT(rel, arg_u0, "%s", m);
	else if (arg_n0 == 3)
		SIFT_CORRUPT(rel, "%s", m);
	else if (arg_n0 == 4)
		ereport((int) arg_i0, (arg_n1 ? errcode((int) arg_n1) : 0, errmsg("%s", m), d ? errdetail("%s", d) : 0, h ? errhint("%s", h) : 0));
	else if (arg_n0 == 5)
		(*arg_p1) = (void *) quote_literal_cstr(sift_index_ident(rel));
	else if (arg_n0 == 6)
		(*arg_p1) = (void *) quote_qualified_identifier(get_namespace_name(RelationGetNamespace(rel)), RelationGetRelationName(rel));
} SIFT_PG_END

SIFT_PG_LEAF(sift_store_pg_gate, (uint32 arg_n0, bool arg_b0, uint32 arg_n1, int64 arg_i0, uint64 arg_u0, SiftErrBuf *err)) {
	if (arg_n0 == 0)
		SIFT_TEST_GATE(sift_test_shrink_gate, 3);
	else if (arg_n0 == 1)
		SIFT_TEST_GATE(arg_b0 && sift_test_release_gate, 6);
#ifdef SIFT_TESTING
	else if (arg_n0 == 2)
		sift_test_phase_wait(arg_n1 == 0 ? SIFT_TEST_PHASE_TOMB : SIFT_TEST_PHASE_TOMB_SWAPPED);
	else if (arg_n0 == 3)
		elog(LOG, "sift tomb rewrite: exclusive hold %lld us, %u entries appended meanwhile, %llu kept", (long long) arg_i0, arg_n1, (unsigned long long) arg_u0);
	else if (arg_n0 == 4)
		SIFT_DIR_TEST_ENTER();
	else if (arg_n0 == 5)
		SIFT_DIR_TEST_POINT(arg_b0);
	else if (arg_n0 == 6)
		SIFT_DIR_TEST_CHAIN_POINT();
	else if (arg_n0 == 7)
		SIFT_DIR_TEST_LEAVE(arg_b0);
#endif
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_bitmap, (uint32 arg_n0, bool *arg_b0, void *arg_p0, void **arg_p2, void *arg_p1, int64 *arg_i0, void **arg_p3, uint64 arg_u0, SiftErrBuf *err)) {
	if (arg_n0 == 0)
		(*arg_b0) = bms_is_empty((Bitmapset *) arg_p0);
	else if (arg_n0 == 1)
	{
		(*arg_p2) = bms_del_members((Bitmapset *) arg_p0, (const Bitmapset *) arg_p1);
		(*arg_i0) = bms_num_members((const Bitmapset *) (*arg_p2));
	}
	else if (arg_n0 == 2)
	{
		(*arg_p2) = RegisterSnapshot(GetTransactionSnapshot());
		(*arg_p3) = sift_mem_allocset_create(CurrentMemoryContext, (const char *) arg_p0);
	}
	else if (arg_n0 == 3)
		(*arg_b0) = sift_check_step((SiftCheck *) arg_p0, arg_u0, (SiftCheckStep) arg_p1, (*arg_p2));
	else if (arg_n0 == 4)
		((void (*) (void *)) arg_p0) (arg_p1);
	else if (arg_n0 == 5)
		(*arg_b0) = ((bool (*) (SiftCheck *, void *)) arg_p0) ((SiftCheck *) arg_p1, (*arg_p2));
	else if (arg_n0 == 6)
		sift_errctx_segment((SiftErrCtx *) arg_p0, arg_u0);
	else if (arg_n0 == 7)
		sift_errctx_whole((SiftErrCtx *) arg_p0);
	else if (arg_n0 == 8)
		SIFT_TEST_GATE(sift_test_check_gate, (int) (*arg_i0));
	else if (arg_n0 == 9)
		sift_mem_assert_within((SiftMemTracker *) arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_catalog, (uint32 arg_n0, uint32 *arg_n1, bool *arg_b0, int64 *arg_i0, int64 *arg_i1,
									 void **arg_p2, void *arg_p0, void **arg_p1, void **arg_p3, uint64 *arg_u0,
									 uint64 *arg_u1, bool arg_b1, uint32 *arg_n2, SiftErrBuf *err))
{
	if (arg_n0 == 0)
	{
		HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) (*arg_n1)));

		(*arg_b0) = tp != NULL;
		if (tp != NULL)
		{
			(*arg_i0) = ((Form_pg_class) GETSTRUCT(tp))->relpages;
			memcpy(&(*arg_i1), &((Form_pg_class) GETSTRUCT(tp))->reltuples, sizeof(float4));
			ReleaseSysCache(tp);
		}
	}
	else if (arg_n0 == 1)
		(*arg_p2) = AllocSetContextCreateInternal((MemoryContext) arg_p0, (const char *) (*arg_p1), ALLOCSET_SMALL_SIZES);
	else if (arg_n0 == 2)
		sift_cseg_decode_unit_leaves((SiftColSegment *) arg_p0, (*arg_n1), (const bool *) (*arg_p1), (SiftColBatch *) (*arg_p2));
	else if (arg_n0 == 3)
		sift_cseg_zone((SiftColSegment *) arg_p0, (int) (*arg_i0), (*arg_n1), (SiftCZone *) (*arg_p1));
	else if (arg_n0 == 4)
		(*arg_p2) = sift_cseg_open((Relation) arg_p0, (const SiftSegEntry *) (*arg_p1), (MemoryContext) (*arg_p3));
	else if (arg_n0 == 5)
		sift_cwbuf_summary((Relation) arg_p0, (const SiftSegEntry *) (*arg_p1), &(*arg_u0), &(*arg_u1));
	else if (arg_n0 == 6)
	{
		if ((*arg_b0))
			sift_bm25_stats_snap((Relation) arg_p0, (const SiftDirSnapshot *) (*arg_p1), (SiftIndexStats *) (*arg_p2));
		else if (arg_b1)
			sift_bm25_stats((Relation) arg_p0, (SiftIndexStats *) (*arg_p2));
		else
			sift_col_stats((Relation) arg_p0, (SiftIndexStats *) (*arg_p2));
	}
	else if (arg_n0 == 7)
		sift_tbl_refresh((Relation) arg_p0, (SiftTblRel *) (*arg_p1));
	else if (arg_n0 == 8)
		sift_tbl_refresh_full((Relation) arg_p0, (SiftTblRel *) (*arg_p1));
	else if (arg_n0 == 9)
		(*arg_n2) = sift_tbl_wbuf_page((Relation) arg_p0, (SiftTblSeg *) (*arg_p1), (*arg_n2));
	else if (arg_n0 == 10)
		(*arg_p1) = (void *) sift_tbl_chains((Relation) arg_p0);
	else if (arg_n0 == 11)
		sift_tbl_maintain((Relation) arg_p0, (*arg_b0), arg_b1, (SiftTblMaintain *) (*arg_p1));
	else if (arg_n0 == 12)
		(*arg_p1) = index_open((*arg_b0) ? sift_rel_must_exist((Oid) (*arg_n2)) : (Oid) (*arg_n2), (LOCKMODE) (*arg_i0));
	else if (arg_n0 == 13)
		index_close((Relation) arg_p0, (LOCKMODE) (*arg_i0));
	else if (arg_n0 == 14)
		sift_col_reads_flush(arg_p0);
	else if (arg_n0 == 15)
		(*arg_b0) = sift_col_promote_tick(arg_p0);
	else if (arg_n0 == 16)
		(*arg_b0) = sift_col_fold_tick(arg_p0);
	else if (arg_n0 == 17)
	{
		const SiftColIndexMeta *meta = sift_col_index_defs((Relation) arg_p0);

		(*arg_i1) = -1;
		for (int i = 0; i < meta->ncols; i++)
			if (meta->cols[i].attno == (int) (*arg_i0) + 1 && meta->cols[i].parent < 0)
			{
				(*arg_i1) = i;
				break;
			}
	}
	else if (arg_n0 == 18)
	{
		(*arg_p1) = (void *) sift_f1_idx_layout((Relation) arg_p0);
		sift_f1_idx_stats((Relation) arg_p0, (SiftSrcStats *) (*arg_p2));
		(*arg_p3) = (void *) sift_col_zones((Relation) arg_p0, false);
	}
	else if (arg_n0 == 19)
		(*arg_p1) = (void *) sift_col_rel((Relation) arg_p0);
	else if (arg_n0 == 20)
		(*arg_p1) = table_open((Oid) (*arg_n1), (LOCKMODE) (*arg_i0));
	else if (arg_n0 == 21)
		table_close((Relation) arg_p0, (LOCKMODE) (*arg_i0));
	else if (arg_n0 == 22)
		(*arg_n1) = sift_meta_resolve_major((Relation) arg_p0);
}
SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_column,
			 (uint32 arg_n0, uint64 *arg_u0, void *arg_p0, int64 arg_i0, int64 arg_i1, int64 arg_i2, void **arg_p2,
			  uint32 *arg_n2, bool *arg_b0, void *arg_p1, bool arg_b2, bool *arg_b1, uint32 *arg_n3, void *arg_p3,
			  uint32 arg_n1, uint64 arg_u1, uint64 arg_u2, SiftErrBuf *err))
{
	if (arg_n0 == 0)
		(*arg_u0) = (uint64) CStringGetTextDatum((const char *) arg_p0);
	else if (arg_n0 == 1)
		part_row_emit((PartRow *) arg_p0);
	else if (arg_n0 == 2)
		put_percent((StatusRow *) arg_p0, (int) arg_i0, arg_i1, arg_i2);
	else if (arg_n0 == 3)
		(*arg_p2) = sift_mops_open_maintain((const SiftMaintOps *) arg_p0, (Oid) (*arg_n2));
	else if (arg_n0 == 4)
		(*arg_b0) = sift_maint_lock((Relation) arg_p1, (*arg_b0));
	else if (arg_n0 == 5)
		(*arg_b0) = ((const SiftMaintOps *) arg_p0)->rewrite_due && ((const SiftMaintOps *) arg_p0)->rewrite_due((Relation) arg_p1);
	else if (arg_n0 == 6)
	{
		uint64		busy = 0;

		(*arg_b0) = ((const SiftMaintOps *) arg_p0)->merge_next((Relation) arg_p1, false, SIFT_GOAL_BACKGROUND, true, &busy) == SIFT_STEP_DONE;
	}
	else if (arg_n0 == 7)
		sift_mops_reclaim_space((const SiftMaintOps *) arg_p0, (Relation) arg_p1, DEBUG1);
	else if (arg_n0 == 8)
		sift_worker_ok((Relation) arg_p1, (SiftJob) (*arg_n2), arg_i0);
	else if (arg_n0 == 9)
		sift_inspect_maintain_table_acl((Relation) arg_p1);
	else if (arg_n0 == 10)
		(*arg_p2) = sift_mem_allocset_create((MemoryContext) arg_p0, (const char *) arg_p1);
	else if (arg_n0 == 11)
	{
		const SiftColUnit *u = (const SiftColUnit *) arg_p0;
		ColUnit    *cu = u->priv;

		if (!arg_b2)
		{
			(*arg_b0) = cu->lane || f1_unit_clean(cu) || !unit_pages_allvisible(cu);
			(*arg_b1) = cu->live != NULL;
			(*arg_n2) = cu->net_dead;
			(*arg_n3) = u->nrows;
		}
		else
		{
			uint32		ndead;

			/* check-memory: allow bounded to one F1 unit */
			cu->live = MemoryContextAllocZero(cu->src->arena, SIFT_COL_NWORDS(u->nrows) * sizeof(uint64));
			ndead = sift_cseg_live_dead(cu->seg, cu->u, cu->live);
			if (sift_cseg_net_has(cu->seg, cu->u, ndead))
				cu->net_dead = ndead;
			(*arg_n2) = cu->net_dead;
		}
	}
	else if (arg_n0 == 12)
		(*arg_p2) = sift_cseg_net_due((SiftColSegment *) arg_p0) ? sift_cseg_net_build((SiftColSegment *) arg_p0) : NULL;
	else if (arg_n0 == 13)
	{
		int			nx = 0;

		(*arg_u0) = sift_col_net_write((SiftWriteTarget *) arg_p1, (SiftColSegment *) arg_p0, (const SiftSegEntry *) (*arg_p2), (StringInfo) arg_p3, &nx);
	}
	else if (arg_n0 == 14)
		((SiftF1Src *) arg_p0)->rd->vet(((SiftF1Src *) arg_p0)->src, &((SiftF1Src *) arg_p0)->unit, (uint64 *) arg_p1);
	else if (arg_n0 == 15)
		(*arg_p2) = (void *) sift_tomb_hot_roots(((SiftF1Src *) arg_p0)->hot, (const uint64 *) arg_p1, (int) arg_i0, (uint64 *) arg_p3);
	else if (arg_n0 == 16)
	{
		SiftF1Src  *s = (SiftF1Src *) arg_p0;

		(*arg_b0) = s->bridge == NULL || s->rd->unit_bridge == NULL || s->rd->unit_bridge(s->src, &s->unit, s->bridge);
	}
	else if (arg_n0 == 17)
		sift_col_pagg_spec((Relation) arg_p0, (SiftCPaggSpec *) arg_p1);
	else if (arg_n0 == 18)
	{
		const SiftMaintOps *ops = (const SiftMaintOps *) arg_p0;

		if (ops != NULL && arg_n1 == 0 && ops->relocated != NULL)
			ops->relocated((Relation) arg_p1, (*arg_u0), arg_u1, arg_u2);
		else if (ops != NULL && arg_n1 == 1 && ops->switched != NULL)
			ops->switched((Relation) arg_p1);
	}
	else if (arg_n0 == 19)
		(*arg_b0) = sift_relid_is_sift_table((Oid) arg_n1);
}
SIFT_PG_END
