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
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "table/f1/ffi.h"
#include "access/reloptions.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "postgres/ffi.h"
#undef corrupt
#include "col/f1/portable.h"
#include "col/pg.h"
#include "core/sift.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#undef corrupt
#include "core/maint/ffi.h"
#include "core/span.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "partitioning/partdesc.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "utils/partcache.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "postgres/callbacks/am.h"
static inline void sift_errctx_whole(SiftErrCtx *ctx) { ctx->segmented = false; }
void		sift_r3_seg_note_corrupt_rel(const SiftColSegment *seg);
void sift_r3_seg_note_corrupt_rel(const SiftColSegment *seg) {
	if (sift_ffi_top != NULL && sift_ffi_top->rel == NULL && seg != NULL)
		sift_ffi_top->rel = seg->index;
}
extern int64 sift_rs_f1_pg_cb(uint32 id, void *p0, void *p1, void *p2, int64 i0, bool b0);
extern const SiftColJournalOps sift_f1_journal_ops;
extern void sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen);
#define F1_STEP_TRAMP(fn, id) static void fn(Relation r, SiftWriteTarget *wt, const void *a) { sift_rs_f1_pg_cb((id), r, wt, (void *) a, 0, false); }
F1_STEP_TRAMP(space_move_tramp, 0)
F1_STEP_TRAMP(space_shift_tramp, 1)
F1_STEP_TRAMP(space_shrink_tramp, 2)
F1_STEP_TRAMP(space_chain_tramp, 3)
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
	else if (arg_n0 == 6) {
		Buffer		b = sift_extend_zeroed_to((Relation) arg_p0, arg_n1);
		(*arg_i0) = (int64) b;
		(*arg_p1) = BufferGetPage(b);
	} else if (arg_n0 == 7) {
		Relation	rel = (Relation) arg_p0;
		SharedInvalidationMessage m = {.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(rel)}};
		if (!arg_b1) {
			if ((*arg_b0))
				SIFT_SPACE_TEST_POINT(3);
			RelationTruncate(rel, arg_n1);
		}
		SendSharedInvalidMessages(&m, 1);
		LocalExecuteInvalidationMessage(&m);
	} else if (arg_n0 == 8) {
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
	} else if (arg_n0 == 9) {
		SiftPageEdit ed;
		sift_page_edit_begin(&ed, (Buffer) (*arg_i0), SIFT_PAGE_DATA_OFFSET);
		sift_page_edit_extra(&ed, (Size) arg_u0, (Size) arg_u1);
		if (arg_u1 > 0 && (*arg_p1) != NULL)
			memcpy((char *) ed.page + arg_u0, (*arg_p1), (Size) arg_u1);
		sift_page_edit_end((Relation) arg_p0, &ed, 1);
	} else if (arg_n0 == 10) {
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
	if (arg_n0 == 0) {
		void	  **slot = (void **) (*arg_p0);
		if (*slot == NULL) {
			HASHCTL		ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(HotLink), .hcxt = (MemoryContext) (*arg_p1)};
			*slot = hash_create("sift_table chain members", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		}
		((HotLink *) hash_search((HTAB *) *slot, &(*arg_u0), HASH_ENTER, NULL))->pred = arg_u1;
	} else if (arg_n0 == 1) {
		HTAB	   *hm = (HTAB *) (*arg_p0);
		HASH_SEQ_STATUS sc;
		HotLink    *l;
		uint32		n = 0;
		HotLink    *links = palloc_array(HotLink, hash_get_num_entries(hm));
		hash_seq_init(&sc, hm);
		while ((l = hash_seq_search(&sc)) != NULL)
			links[n++] = *l;
		hash_destroy(hm);
		(*arg_p1) = links;
		(*arg_n1) = n;
	} else if (arg_n0 == 2)
		(*arg_p1) = sift_regrow_to((MemoryContext) (*arg_p0), (*arg_p1), (Size) (*arg_u0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_transaction, (uint32 arg_n1, uint32 arg_n0, bool *arg_b0, bool *arg_b1, void *arg_p0, SiftErrBuf *err)) {
	TransactionId xid = (TransactionId) arg_n1;
	if (arg_n0 == 0) {
		if (!TransactionIdIsNormal(xid))
			(*arg_b0) = (*arg_b1) = TransactionIdIsValid(xid);
		else {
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
	} else
		(*arg_b0) = sift_vis_removable_xid(((Snapshot) arg_p0)->vistest, xid);
} SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_callback, (uint32 arg_n0, bool *arg_b0, void *arg_p0, void *arg_p1, void *arg_p2, uint32 arg_n1, void *arg_p3, void *arg_p4, SiftErrBuf *err)) {
	if (arg_n0 == 5)
		(*arg_b0) = ((bool (*) (Relation, const SiftSegEntry *)) arg_p0) ((Relation) arg_p1, (const SiftSegEntry *) arg_p2);
	else if (arg_n0 == 6)
		(*arg_b0) = ((bool (*) (Relation)) arg_p0) ((Relation) arg_p1);
	else if (arg_n0 == 7)
		((SiftLaneLinkFill) arg_p0) ((Page) arg_p1, (Page) arg_p2, arg_p3);
	else if (arg_n0 == 8)
		(*arg_b0) = arg_n1 > 1 ? (!arg_p1 || ((SiftTombKeepDv) arg_p1) ((SiftTomb *) arg_p2, arg_n1, arg_p3)) : ((SiftTombKeep) arg_p0) ((SiftTomb *) arg_p2, arg_p3);
	else if (arg_n0 == 10)
		(*arg_b0) = ((SiftMetaMutator) arg_p0) ((SiftMetaPageData *) arg_p1, arg_p2);
	else if (arg_n0 == 11)
		sift_dirpart_mutate((SiftDirParts *) arg_p0, (const SiftDirChange *) arg_p1, (SiftMetaPageData *) arg_p2, (SiftDirectoryData *) arg_p3, (Page) arg_p4);
	else if (arg_n0 == 12)
		(*arg_b0) = ((SiftFreeListVisit) arg_p0) (arg_n1, (const SiftFreeListData *) arg_p1, arg_p2);
	else if (arg_n0 == 13) {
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
	if (arg_n0 == 2) {
		(*arg_p2) = RegisterSnapshot(GetTransactionSnapshot());
		(*arg_p3) = sift_mem_allocset_create(CurrentMemoryContext, (const char *) arg_p0);
	} else if (arg_n0 == 3)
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
	if (arg_n0 == 0) {
		HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) (*arg_n1)));
		(*arg_b0) = tp != NULL;
		if (tp != NULL) {
			(*arg_i0) = ((Form_pg_class) GETSTRUCT(tp))->relpages;
			memcpy(&(*arg_i1), &((Form_pg_class) GETSTRUCT(tp))->reltuples, sizeof(float4));
			ReleaseSysCache(tp);
		}
	} else if (arg_n0 == 1)
		(*arg_p2) = AllocSetContextCreateInternal((MemoryContext) arg_p0, (const char *) (*arg_p1), ALLOCSET_SMALL_SIZES);
	else if (arg_n0 == 2)
		sift_cseg_decode_unit_leaves((SiftColSegment *) arg_p0, (*arg_n1), (const bool *) (*arg_p1), (SiftColBatch *) (*arg_p2));
	else if (arg_n0 == 3)
		sift_cseg_zone((SiftColSegment *) arg_p0, (int) (*arg_i0), (*arg_n1), (SiftCZone *) (*arg_p1));
	else if (arg_n0 == 4)
		(*arg_p2) = sift_cseg_open((Relation) arg_p0, (const SiftSegEntry *) (*arg_p1), (MemoryContext) (*arg_p3));
	else if (arg_n0 == 5)
		sift_cwbuf_summary((Relation) arg_p0, (const SiftSegEntry *) (*arg_p1), &(*arg_u0), &(*arg_u1));
	else if (arg_n0 == 6) {
		if ((*arg_b0))
			sift_bm25_stats_snap((Relation) arg_p0, (const SiftDirSnapshot *) (*arg_p1), (SiftIndexStats *) (*arg_p2));
		else if (arg_b1)
			sift_bm25_stats((Relation) arg_p0, (SiftIndexStats *) (*arg_p2));
		else
			sift_col_stats((Relation) arg_p0, (SiftIndexStats *) (*arg_p2));
	} else if (arg_n0 == 7)
		sift_tbl_refresh((Relation) arg_p0, (SiftTblRel *) (*arg_p1));
	else if (arg_n0 == 8)
		sift_tbl_refresh_full((Relation) arg_p0, (SiftTblRel *) (*arg_p1));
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
	else if (arg_n0 == 17) {
		const SiftColIndexMeta *meta = sift_col_index_defs((Relation) arg_p0);
		(*arg_i1) = -1;
		for (int i = 0; i < meta->ncols; i++)
			if (meta->cols[i].attno == (int) (*arg_i0) + 1 && meta->cols[i].parent < 0) {
				(*arg_i1) = i;
				break;
			}
	} else if (arg_n0 == 18) {
		(*arg_p1) = (void *) sift_f1_idx_layout((Relation) arg_p0);
		sift_f1_idx_stats((Relation) arg_p0, (SiftSrcStats *) (*arg_p2));
		(*arg_p3) = (void *) sift_col_zones((Relation) arg_p0, false);
	} else if (arg_n0 == 19)
		(*arg_p1) = (void *) sift_col_rel((Relation) arg_p0);
	else if (arg_n0 == 22)
		(*arg_n1) = sift_meta_resolve_major((Relation) arg_p0);
}
SIFT_PG_END
SIFT_PG_LEAF(sift_store_pg_column,
			 (uint32 arg_n0, uint64 *arg_u0, void *arg_p0, int64 arg_i0, int64 arg_i1, int64 arg_i2, void **arg_p2,
			  uint32 *arg_n2, bool *arg_b0, void *arg_p1, void *arg_p3,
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
	else if (arg_n0 == 6) {
		uint64		busy = 0;
		(*arg_b0) = ((const SiftMaintOps *) arg_p0)->merge_next((Relation) arg_p1, false, SIFT_GOAL_BACKGROUND, true, &busy) == SIFT_STEP_DONE;
	} else if (arg_n0 == 7)
		sift_mops_reclaim_space((const SiftMaintOps *) arg_p0, (Relation) arg_p1, DEBUG1);
	else if (arg_n0 == 8)
		sift_worker_ok((Relation) arg_p1, (SiftJob) (*arg_n2), arg_i0);
	else if (arg_n0 == 9)
		sift_inspect_maintain_table_acl((Relation) arg_p1);
	else if (arg_n0 == 10)
		(*arg_p2) = sift_mem_allocset_create((MemoryContext) arg_p0, (const char *) arg_p1);
	else if (arg_n0 == 12)
		(*arg_p2) = sift_cseg_net_due((SiftColSegment *) arg_p0) ? sift_cseg_net_build((SiftColSegment *) arg_p0) : NULL;
	else if (arg_n0 == 13) {
		int			nx = 0;
		(*arg_u0) = sift_col_net_write((SiftWriteTarget *) arg_p1, (SiftColSegment *) arg_p0, (const SiftSegEntry *) (*arg_p2), (StringInfo) arg_p3, &nx);
	} else if (arg_n0 == 14)
		((SiftF1Src *) arg_p0)->rd->vet(((SiftF1Src *) arg_p0)->src, &((SiftF1Src *) arg_p0)->unit, (uint64 *) arg_p1);
	else if (arg_n0 == 15)
		(*arg_p2) = (void *) sift_tomb_hot_roots(((SiftF1Src *) arg_p0)->hot, (const uint64 *) arg_p1, (int) arg_i0, (uint64 *) arg_p3);
	else if (arg_n0 == 16) {
		SiftF1Src  *s = (SiftF1Src *) arg_p0;
		(*arg_b0) = s->bridge == NULL || s->rd->unit_bridge == NULL || s->rd->unit_bridge(s->src, &s->unit, s->bridge);
	} else if (arg_n0 == 18) {
		const SiftMaintOps *ops = (const SiftMaintOps *) arg_p0;
		if (ops != NULL && arg_n1 == 0 && ops->relocated != NULL)
			ops->relocated((Relation) arg_p1, (*arg_u0), arg_u1, arg_u2);
		else if (ops != NULL && arg_n1 == 1 && ops->switched != NULL)
			ops->switched((Relation) arg_p1);
	} else if (arg_n0 == 19)
		(*arg_b0) = sift_relid_is_sift_table((Oid) arg_n1);
}
SIFT_PG_END
bool sift_agg_scope = true;
double sift_scope_max_multiplicity = 3.0;
int sift_col_scope_refresh_pct = 10;
bool sift_col_journal_empty = false;
bool sift_col_journal_validating = false;
static bool btree_memo_hooked;
static SiftCatMemo scope_memos[3];
typedef struct GmBuf {
	int64 *m;
	uint32 n, space, cap;
	bool over;
	AttrNumber member;
} GmBuf;
static void btree_memo_inval(Datum a, int c, uint32 h) { sift_rs_f2b_btree_memo_inval(h); }
static bool is_pair_btree(Relation idx, AttrNumber m, AttrNumber k) {
	const FormData_pg_index *i = idx->rd_index;
	return idx->rd_rel->relam == BTREE_AM_OID && i->indimmediate && i->indisvalid &&
	       i->indisready && i->indnatts == 2 && i->indnkeyatts == 2 &&
	       ((i->indkey.values[0] == m && i->indkey.values[1] == k) ||
	        (i->indkey.values[0] == k && i->indkey.values[1] == m));
}
static uint64 groups_oldest_cb(void *a pg_attribute_unused()) { return sift_rs_sj_groups_oldest(); }
static bool groups_evict_one_cb(void *a pg_attribute_unused()) { return sift_rs_sj_groups_evict_one(); }
static void groups_evict_all_cb(void *a pg_attribute_unused()) { sift_rs_sj_groups_evict_all(); }
static const SiftCacheKind groups_kind = {"col_scope_groups", groups_oldest_cb, groups_evict_one_cb,
                                          groups_evict_all_cb, NULL};
static void groups_fill_cb(SiftConnTags *t, void *arg) { CF_CALL(NULL, sift_rs_sj_groups_fill(t, arg, &_sift_eb)); }
static bool member_of_group(void *arg, TupleTableSlot *slot)
{
	GmBuf *buf = arg;
	int64 m;
	if (sift_conn_slot_word(slot, buf->member, &m)) {
		if (buf->n == buf->space) {
			buf->space = Max(64U, buf->space * 2);
			SIFT_REGROW(buf->m, mul_size((Size) buf->space, sizeof(int64)));
		}
		buf->m[buf->n++] = m;
	}
	return !buf->over;
}
List * sift_scope_index_predicate(Oid indexoid) {
	Relation idx = index_open(indexoid, AccessShareLock);
	List *pred = list_copy(RelationGetIndexPredicate(idx));
	index_close(idx, AccessShareLock);
	return pred;
}
#ifdef SIFT_TESTING
static void probe_journals_cb(void *arg) { CF_CALL(((void **) arg)[0], sift_rs_scope_probe_open_close(((void **) arg)[0], (int) (uintptr_t) ((void **) arg)[1], ((void **) arg)[2], &_sift_eb)); }
int sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed) {
	int counted = 0;
	void *a[3] = {index, (void *) (uintptr_t) scope, &counted};
	*failed = false;
	sift_rs_scope_probe_arm(fail_at);
	ErrorData *e = sift_run_in_subxact(probe_journals_cb, a, NULL, NULL, 0);
	if (e) {
		FreeErrorData(e);
		*failed = true;
	}
	return counted;
}
#endif
static char * owner_scope_text(Oid owner, Oid am, Oid *fact) {
	HeapTuple itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(owner));
	if (!HeapTupleIsValid(itup))
		return NULL;
	Form_pg_index ix = (Form_pg_index) GETSTRUCT(itup);
	*fact = ix->indrelid;
	AttrNumber member = ix->indnatts > 0 ? ix->indkey.values[0] : InvalidAttrNumber;
	HeapTuple ctup =
	    ix->indisvalid && ix->indisready ? SearchSysCache1(RELOID, ObjectIdGetDatum(owner)) : NULL;
	ReleaseSysCache(itup);
	if (!HeapTupleIsValid(ctup))
		return NULL;
	Oid owner_am = ((Form_pg_class) GETSTRUCT(ctup))->relam;
	bool isnull;
	Datum opts = SysCacheGetAttr(RELOID, ctup, Anum_pg_class_reloptions, &isnull);
	char *text = NULL;
	if (!isnull && (owner_am == am || owner_am == sift_catalog()->scope_am)) {
		const char *opt = owner_am == sift_catalog()->scope_am ? "pairs" : "scope";
		foreach_node(DefElem, d, untransformRelOptions(opts)) if (strcmp(d->defname, opt) == 0)
		    text = defGetString(d);
	}
	ReleaseSysCache(ctup);
	if (text == NULL || owner_am != sift_catalog()->scope_am)
		return text;
	char *attname = member > 0 ? get_attname(*fact, member, true) : NULL;
	return attname != NULL ? psprintf("_scope: %s -> %s", quote_identifier(attname), text) : NULL;
}
typedef struct SpecView {
	const char *key_name, *fk, *schema, *name, *a, *b, *index_name, *text;
	List *cols_list;
	double max_mult;
	bool has_joined, has_cols;
} SpecView;
typedef struct ScopeColumn {
	const char *refusal, *label;
	Oid typid;
	bool is_virtual, selectable, rls, temporary, partition, row_security;
} ScopeColumn;
void sift_sc_spec_view(const SiftScopeSpec *spec, int hop, SpecView *out) {
	const SiftScopeRel *rel = &spec->rel;
	if (hop == 1)
		rel = spec->joined;
	else if (hop != 0)
		rel = spec->via;
	if (!rel)
		return;
	*out = (SpecView){spec->key_name,
	                  spec->fk,
	                  rel->schema,
	                  rel->name,
	                  rel->a,
	                  rel->b,
	                  rel->index_name,
	                  spec->text,
	                  spec->cols,
	                  spec->max_multiplicity,
	                  spec->joined != NULL,
	                  spec->cols != NIL};
}
SiftStatus sift_sc_spec(Relation index, int ord, int *count, SiftScopeSpec **spec, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		SiftScopeSpecs *specs = sift_scope_specs(index);
		*count = specs ? specs->n : 0;
		*spec = ord >= 0 && ord < *count ? specs->s[ord] : NULL;
	); }
SiftStatus sift_sc_has_specs(Relation index, bool *present, SiftErrBuf *eb) { CF_TRY(eb, *present = sift_scope_specs(index) != NULL); }
SiftStatus sift_sc_column(Relation rel, AttrNumber att, ScopeColumn *out, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		Oid rid = RelationGetRelid(rel), role = GetUserId();
		Form_pg_attribute fa = att > 0 ? TupleDescAttr(RelationGetDescr(rel), att - 1) : NULL;
		out->is_virtual = fa && sift_attr_is_virtual(fa);
		out->selectable = pg_class_aclcheck(rid, role, ACL_SELECT) == ACLCHECK_OK ||
		                  (fa && pg_attribute_aclcheck(rid, att, role, ACL_SELECT) == ACLCHECK_OK);
		out->rls = check_enable_rls(rid, InvalidOid, true) == RLS_ENABLED;
		out->temporary = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
		out->refusal = fa ? sift_keymap_column_refusal(fa->atttypid, fa->attcollation) : NULL;
		out->label = fa ? format_type_be(fa->atttypid) : GetUserNameFromId(role, false);
		out->typid = fa ? fa->atttypid : InvalidOid;
		out->partition = rel->rd_rel->relispartition;
		out->row_security = rel->rd_rel->relrowsecurity;
	); }
SiftStatus sift_sc_memo_hashes(Oid index, Oid btree, uint32 *ihash, uint32 *bhash, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		if (!btree_memo_hooked) {
			sift_syscache_register(RELOID, btree_memo_inval, 0);
			btree_memo_hooked = true;
		}
		*ihash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(index));
		*bhash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(btree));
	); }
SiftStatus sift_sc_predicate(Oid index, List **pred, SiftErrBuf *eb) { CF_TRY(eb, *pred = sift_scope_index_predicate(index)); }
SiftStatus sift_sc_predicate_text(Oid index, Relation rel, char **text, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		List *pred = sift_scope_index_predicate(index);
		*text = pred ? deparse_expression(
		                   (Node *) make_ands_explicit(pred),
		                   deparse_context_for(RelationGetRelationName(rel), RelationGetRelid(rel)),
		                   false, false)
		             : NULL;
	); }
SiftStatus sift_sc_predicate_attrs(Oid index, AttrNumber *attrs, int *count, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		Bitmapset *atts = NULL;
		int x = -1;
		*count = 0;
		pull_varattnos((Node *) sift_scope_index_predicate(index), 1, &atts);
		while ((x = bms_next_member(atts, x)) >= 0 && *count < 32)
			attrs[(*count)++] = x + FirstLowInvalidHeapAttributeNumber;
	); }
SiftStatus sift_sc_needs(List *needs, Relation rel, AttrNumber member, AttrNumber key, List **out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_scope_keystore_needs(needs, rel, member, key)); }
SiftStatus sift_sc_ensure(List *needs, Relation index, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		sift_keystore_ensure_all(needs, index);
		list_free_deep(needs);
	); }
SiftStatus sift_sc_set_option(Relation index, const char *text, SiftErrBuf *eb) { CF_TRY(eb, sift_col_set_option(index, "scope", text)); }
bool sift_sc_pair(Relation index, AttrNumber member, AttrNumber key, bool *unique) {
	*unique = index->rd_index->indisunique;
	return is_pair_btree(index, member, key);
}
SiftStatus sift_sc_parent(Relation rel, Relation edge, Oid *out, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		Relation par = table_open(edge->rd_index->indrelid, AccessShareLock);
		sift_phase_visit(sift_resource_id(col_journal_connect, keep_parent_key_visits, count));
		*out = sift_f2_journal_bind_lock( par, edge, sift_conn_parent_key(rel, edge->rd_index->indrelid), "connect")
		           .unique_oid;
		table_close(par, NoLock);
	); }
SiftStatus sift_sc_index_ref(Relation index, const char **out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_col_index_ref(index)); }
void sift_sc_count_btree(void) { SIFT_PLAN_COUNT(btrees); }
SiftStatus sift_sc_am(Oid *am, SiftErrBuf *eb) { CF_TRY(eb, *am = sift_catalog()->scope_am); }
SiftStatus sift_sc_memo_begin(int ring, uint64 *generation, SiftErrBuf *eb) { CF_TRY(eb, *generation = sift_catmemo_begin(&scope_memos[ring])); }
bool sift_sc_memo_valid(int ring, uint64 generation) { return sift_catmemo_valid(&scope_memos[ring], generation); }
SiftStatus sift_sc_vouches(Relation rel, Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, int *why, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		SiftConnStamp from = sift_scope_journal_read_stamp(rel, stamp, snap);
		*why = sift_conn_vouches(heap, index, &from, snap);
	); }
SiftStatus sift_sc_changed_by(Relation rel, Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, SiftConnTags *tags, SiftConnKeys *keys, int *why, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		SiftConnStamp from = sift_scope_journal_read_stamp(rel, stamp, snap);
		*why = sift_conn_changed_by(heap, index, &from, snap, cap, true, tags, keys);
	); }
SiftStatus sift_sc_group_members(Relation heap, Snapshot snap, const SiftConnKeys *groups, Oid btree, uint32 cap, AttrNumber key, AttrNumber member, int64 **members, uint32 *count, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		GmBuf buf = {.cap = cap, .member = member};
		if (groups->n) {
			SiftConnProbe *p =
			    sift_conn_probe_begin_on(CurrentMemoryContext, heap, btree, key, snap);
			SiftConnProbeScan scan;
			sift_conn_probe_reads(p, member, InvalidAttrNumber);
			sift_conn_probe_open(p, &scan);
			for (uint32 i = 0; i < groups->n && !buf.over; i++)
				sift_conn_probe_key(p, &scan, groups->keys[i], member_of_group, &buf);
			sift_conn_probe_close(&scan);
		}
		*members = buf.m;
		*count = buf.n;
	); }
SiftStatus sift_sc_groups(Relation index, int ord, SiftKeyMap *km, Snapshot snap, const int64 *keys, uint32 nkeys, int64 **result, uint32 *count, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		Relation heap = table_open(sift_scope_fact_oid(index), AccessShareLock);
		*result = sift_scope_groups(heap, index, ord, km, snap, keys, nkeys, count);
		table_close(heap, NoLock);
	); }
SiftStatus sift_sc_lazy_tags(AttrNumber att, void *arg, SiftConnTags **tags, SiftErrBuf *eb) {
	CF_TRY(eb, *tags = palloc0(sizeof(SiftConnTags));
		   (*tags)->att = att;
		   (*tags)->fill = groups_fill_cb;
		   (*tags)->arg = arg);
}
SiftStatus sift_sc_enable(Relation heap, Relation index, bool read_after, AttrNumber att, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		LockRelationOid(RelationGetRelid(index), ShareUpdateExclusiveLock);
		(void) sift_conn_enable(heap, index, read_after, att);
	); }
SiftStatus sift_sc_snapshot(Snapshot *snap, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		*snap =
		    RegisterSnapshot(IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot());
	); }
SiftStatus sift_sc_paid(Relation index, const SiftMetaPageData *meta, int ord, uint64 *paid, SiftErrBuf *eb) { CF_TRY(eb, *paid = sift_scope_paid(index, meta, ord)); }
SiftStatus sift_sc_kept(Relation index, int ord, int *kept, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		int all;
		sift_scope_columns(index, sift_scope_specs(index)->s[ord]->key_name, kept, &all);
	); }
void sift_sc_register_groups(void) { sift_cache_register(&groups_kind); }
SiftStatus sift_sc_rows(Relation rel, double *rows, SiftErrBuf *eb) { CF_TRY(eb, *rows = sift_conn_rows_of(rel)); }
SiftStatus sift_sc_owner_specs(Oid owner, Relation index, Oid *fact, int *count, SiftScopeSpec ***out, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		const char *text = owner_scope_text(owner, index->rd_rel->relam, fact);
		const char *err = NULL;
		SiftScopeSpecs *specs =
		    text && strcmp(text, "off") != 0 ? sift_scope_parse(text, &err) : NULL;
		*count = specs ? specs->n : 0;
		*out = specs ? specs->s : NULL;
	); }
extern const struct {
	uint64 (*sift_member_hash)(Oid typid, Datum d);
	SiftKeyMap *(*sift_keymap_open)(Relation rel, AttrNumber att, bool write);
	Oid (*sift_keymap_collation)(const SiftKeyMap *m);
	Oid (*sift_keymap_typid)(const SiftKeyMap *m);
	void (*sift_keymap_collect_begin)(SiftKeyMap *m);
	uint32 *(*sift_keymap_collect_end)(SiftKeyMap *m, bool keep_codes);
	bool (*sift_keymap_code)(SiftKeyMap *m, Datum d, int64 *code);
	Datum (*sift_keymap_datum)(SiftKeyMap *m, int64 code);
} sift_fn_tbl_3_keymap;
#define sift_member_hash (sift_fn_tbl_3_keymap.sift_member_hash)
#define sift_keymap_open (sift_fn_tbl_3_keymap.sift_keymap_open)
#define sift_keymap_collation (sift_fn_tbl_3_keymap.sift_keymap_collation)
#define sift_keymap_typid (sift_fn_tbl_3_keymap.sift_keymap_typid)
#define sift_keymap_collect_begin (sift_fn_tbl_3_keymap.sift_keymap_collect_begin)
#define sift_keymap_collect_end (sift_fn_tbl_3_keymap.sift_keymap_collect_end)
#define sift_keymap_code (sift_fn_tbl_3_keymap.sift_keymap_code)
#define sift_keymap_datum (sift_fn_tbl_3_keymap.sift_keymap_datum)
typedef struct ScopeSrcC {
	Relation rel;
	Oid btree;
	AttrNumber a, b;
	SiftKeyMap *km, *kma;
} ScopeSrcC;
static bool option_holds(Datum options, const char *name, const char *value) {
	ListCell *lc;
	foreach (lc, untransformRelOptions(options)) {
		DefElem *d = lfirst(lc);
		if (strcmp(d->defname, name) == 0)
			return value != NULL && strcmp(defGetString(d), value) == 0;
	}
	return value == NULL;
}
static void write_options(Relation index, List *defs, bool reset, bool validate) {
	Relation pgclass = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple tuple, newtuple;
	ItemPointerData otid;
	Datum old, newopts, values[Natts_pg_class] = {0};
	bool isnull, nulls[Natts_pg_class] = {false}, repl[Natts_pg_class] = {false};
	List *todo = NIL;
	sift_catalog_write_guard("an index option");
	CommandCounterIncrement();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "sift_col: no pg_class row for index %u", RelationGetRelid(index));
	otid = tuple->t_self;
	LockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	old = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);
	foreach_node(DefElem, def, defs) if (!option_holds(isnull ? (Datum)0 : old, def->defname, reset ? NULL : defGetString(def))) todo = lappend(todo, def);
	if (todo != NIL) {
		newopts = transformRelOptions(isnull ? (Datum)0 : old, todo, NULL, NULL, false, reset);
		if (validate)
			(void)index_reloptions(index->rd_indam->amoptions, newopts, true);
		values[Anum_pg_class_reloptions - 1] = newopts, nulls[Anum_pg_class_reloptions - 1] = newopts == (Datum)0, repl[Anum_pg_class_reloptions - 1] = true;
		newtuple = heap_modify_tuple(tuple, RelationGetDescr(pgclass), values, nulls, repl);
		sift_cat_update(pgclass, newtuple), heap_freetuple(newtuple);
	}
	UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	ReleaseSysCache(tuple), table_close(pgclass, RowExclusiveLock);
	if (todo != NIL) {
		CommandCounterIncrement();
		sift_maint_options_written(index);
	}
}
static void r3_lower_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) {
	sift_rs_scope_floor_lower_cb(m, d, (const SiftScopeStamps *)a);
}
static void r3_put_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d pg_attribute_unused(), Page e pg_attribute_unused(), void *a) {
	sift_rs_scope_floor_put_cb(m, (const SiftScopeStamps *)a);
}
SiftStatus sift_pg_f1_col_set_option(void *ptr, void *name, void *value, SiftErrBuf *err) {
	CF_TRY(err, sift_col_set_option(ptr, name, value));
}
SiftStatus sift_pg_f1_scope_info(void *ptr, void *mcxt, uint64 *out_result, int64 *out_num, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr;
	SiftScopeSpecs * sp;
	*out_result = (!sift_col_is_index(index) || (sp = sift_scope_specs(index)) == NULL)
																			 ? 0
																			 : (*out_num = sp->n, *out_ptr2 = sp, *out_ptr3 = (void *)sift_col_rel_private(index, mcxt), *out_value = index->rd_index->indrelid, 1));
}
SiftStatus sift_pg_f1_scope_relation(void *ptr, void *specs, int64 num, void *src0, int64 num2, void *rel_p, void *heap, void *mcxt, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(
		err, *out_num = num;
		Relation index = ptr;
		const SiftScopeSpec *sp = ((SiftScopeSpecs *)specs)->s[*out_num];
		ScopeSrcC *src = src0;
		if (num2 == 0) {
			const SiftColRel *r = rel_p;
			src->btree = sift_scope_relation_index(heap, index, sp, &src->rel, &src->a, &src->b);
			MemoryContext old = MemoryContextSwitchTo(mcxt);
			src->km = sift_keymap_open(src->rel, src->b, true), src->kma = sift_keymap_transient(src->rel, src->a);
			MemoryContextSwitchTo(old);
			*out_result = (*out_num = r->first[r->schema->cols[r->scope_leaf[*out_num]].attno], sp->joined ? 3 : 1);
		} else {
			src->btree = sift_scope_hop_index(heap, index, sp, (int)num2, &src->rel, &src->a, &src->b);
			*out_result = 0;
		});
}
SiftStatus sift_pg_f1_scope_config(void *ptr, void *nj_out, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs *sp = sift_scope_specs(ptr);
	for (int i = 0; i < sp->n; i++)
		((int *)nj_out)[i] = sift_scope_njournals(sp->s[i]);
	*out_result = (uint64)sp->n);
}
SiftStatus sift_pg_f1_scope_count(void *ptr, void *heap, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs * sp;
	*out_result = (*out_num = (sift_col_is_index(ptr) && (sp = sift_scope_specs(ptr)) != NULL) ? sp->n : 0, RelationGetNumberOfBlocks((Relation)heap)));
}
SiftStatus sift_pg_f1_scope_attribute(void *ptr, void *heap, int64 scope, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, AttrNumber att = get_attnum(RelationGetRelid((Relation)heap), sift_scope_specs(ptr)->s[scope]->fk);
	*out_result = (*out_num = att, get_atttype(RelationGetRelid((Relation)heap), att)));
}
SiftStatus sift_pg_f1_scope_journal(void *ptr, int64 scope, uint64 value, uint64 value2, double ratio, double se, int64 num, uint64 run_blocks, uint64 nblocks, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(
		err, *out_value = value;
		*out_value2 = value2;
		const SiftScopeSpec *sp = sift_scope_specs(ptr)->s[scope];
		double sigmas = 0, rows = 0;
		memcpy(&sigmas, out_value, sizeof(sigmas)), memcpy(&rows, out_value2, sizeof(rows)); if (ratio - sigmas * se > sp->max_multiplicity) {
			uint64 scaled = (uint64)(rows / ((double)num * (uint32)run_blocks) * (uint32)nblocks);
			double est = ratio * (double)scaled;
			sift_scope_refuse(sp->key_name, sp->max_multiplicity, (uint64)est, scaled, true, 0, 0);
		});
}
SiftStatus sift_pg_f1_scope_limit_error(uint64 max_entries, void *ptr pg_attribute_unused(), SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", (uint32)max_entries),
								errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table."))));
}
SiftStatus sift_pg_f1_scope_index_error(void *ptr, SiftErrBuf *err) {
	CF_TRY(err,
		   ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation)ptr), sift_col_format_minor),
						   errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or "
									 "more, and a release before 5.0 cannot read it.",
									 SIFT_COL_FORMAT_PRESENCE),
						   errhint("Build it at the normal setting, or build the index without the scope, which "
								   "an older library reads."))));
}
SiftStatus sift_pg_f1_keymap_collect_begin(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, sift_keymap_collect_begin(ptr));
}
SiftStatus sift_pg_f1_keymap_collect_end(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, (void)sift_keymap_collect_end(ptr, false));
}
SiftStatus sift_pg_f1_keymap_code(void *km, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64)sift_keymap_code(km, (Datum)datum, out_num));
}
void sift_pg_f1_keymap_typid(void *km, uint64 *out_result) {
	*out_result = sift_keymap_typid(km);
}
void sift_pg_f1_keymap_collation(void *pr, uint64 *out_result) {
	*out_result = sift_keymap_collation(pr);
}
SiftStatus sift_pg_f1_keymap_datum(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64)sift_keymap_datum(ptr, num));
}
static SiftStatus f1_dir_cb(void *ptr, SiftDirMutator fn, void *arg, SiftErrBuf *err) {
	CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = fn, .arg = arg, .extra = InvalidBuffer}));
}
SiftStatus sift_pg_f1_lower_directory(void *ptr, void *mine, SiftErrBuf *err) {
	return f1_dir_cb(ptr, r3_lower_dir_fn, mine, err);
}
SiftStatus sift_pg_f1_put_directory(void *ptr, void *fs, SiftErrBuf *err) {
	return f1_dir_cb(ptr, r3_put_dir_fn, fs, err);
}
SiftStatus sift_pg_f1_keymap_type(uint64 typid, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (!sift_keymap_type((Oid)typid)) ? 0 : (*out_num = (int64)sift_member_hash((Oid)typid, (Datum)datum), 1));
}
SiftStatus sift_pg_f1_col_is_index(void *ptr, void *mcxt, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr;
	const SiftColRel *rel = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
		   *out_result = (!rel || !rel->f1 || rel->f1->nconn == 0)
							 ? 0
							 : (*out_ptr2 = (void *)sift_col_rel_private(index, mcxt), *out_ptr3 = sift_conn_specs(index), *out_value = index->rd_index->indrelid, (uint64)((const SiftColRel *)*out_ptr2)->f1->nconn));
}
SiftStatus sift_pg_f1_conn_index_column(void *ptr, void *ptr2, void *rel_p, void *specs, int64 num, uint64 *out_result, void **out_ptr3, int64 *out_num2, int64 *out_num, int64 *out_num3, double *out_value,
										SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation heap = ptr, index = ptr2, parent = NULL;
	const SiftColRel *r = rel_p;
	const SiftConnSpec *s = ((SiftConnSpecs *)specs)->c[*out_num];
		   int a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk));
		   Oid pidx = sift_conn_route_serving(heap, index, s, &parent);
		   *out_ptr3 = parent, *out_num2 = r->f1->conn_found[*out_num], *out_num = r->first[a];
		   if (OidIsValid(pidx))
		   	*out_num3 = get_attnum(RelationGetRelid(parent), s->parent_key), *out_value = sift_conn_rows_of(parent);
		   *out_result = pidx);
}
SiftStatus sift_pg_f1_conn_route_serving(void *ptr, void *heap, void *specs, int64 num, void *snap, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, uint64 *out_value2, double *out_value3,
										 SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		Relation index = ptr, parent = NULL;
		Oid pidx = sift_conn_route_serving(heap, index, ((SiftConnSpecs *)specs)->c[num], &parent);
		*out_ptr2 = parent, *out_ptr3 = NULL;
		*out_result = 0;
		if (OidIsValid(pidx)) {
			Relation pi = index_open(pidx, AccessShareLock);
			SiftConnStamp now = {0};
			bool v;
#ifdef SIFT_TESTING
			sift_col_test_inval(index);
#endif
			*out_ptr3 = pi;
			v = sift_conn_take(parent, pi, snap, &now) == SIFT_CONN_OK;
			*out_result = (*out_value = now.lineage, *out_value2 = v ? sift_conn_horizon(pi) : 0, *out_value3 = Max(pi->rd_rel->reltuples, 1), v);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
void sift_col_set_option(Relation index, const char *name, const char *value) {
	write_options(index, list_make1(makeDefElem((char *)name, value ? (Node *)makeString(pstrdup(value)) : NULL, -1)), value == NULL, true);
}
void sift_col_set_options(Relation index, List *defs) {
	write_options(index, defs, false, false);
}
