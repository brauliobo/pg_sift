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
	void (*sift_maint_promote_n)(Relation index, uint64 sealed, uint32 records, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease, const char *what, TimestampTz start, int64 docs);
	void (*sift_mops_cut_free_end)(const SiftMaintOps *ops, Relation index);
	Relation (*sift_mops_open)(const SiftMaintOps *ops, Oid indexoid, LOCKMODE lock);
	bool (*sift_maint_register_worker)(Relation index, SiftWorkerKind kind);
	bool (*sift_maint_stay_begin)(Oid indexoid, SiftWorkerKind kind);
	void (*sift_maint_worker_stay)(Oid indexoid, TimestampTz start, SiftWorkerStep step);
} sift_fn_tbl_14_core_ops_req;
#define sift_maint_promote_n (sift_fn_tbl_14_core_ops_req.sift_maint_promote_n)
#define sift_mops_cut_free_end (sift_fn_tbl_14_core_ops_req.sift_mops_cut_free_end)
#define sift_mops_open (sift_fn_tbl_14_core_ops_req.sift_mops_open)
#define sift_maint_register_worker (sift_fn_tbl_14_core_ops_req.sift_maint_register_worker)
#define sift_maint_stay_begin (sift_fn_tbl_14_core_ops_req.sift_maint_stay_begin)
#define sift_maint_worker_stay (sift_fn_tbl_14_core_ops_req.sift_maint_worker_stay)
#ifdef SIFT_TESTING
bool sift_test_no_track = false, sift_test_no_chain_root = false;
int sift_test_col_track_gate = 0, sift_test_col_track_decided_gate = 0;
#endif
#define ORPHAN_LOCK_TIMEOUT_MS "20"
#define ORPHAN_SHM_NAME "sift_col_orphans_1"
#define ORPHAN_SHM_SLOTS 64
#define ORPHAN_PENDING_XIDS 8
typedef struct OrphanDbSlot { Oid db; uint32 state; int32 worker_pid, procno; TimestampTz claim_ts; uint64 seq; TimestampTz fired_at; TransactionId xids[ORPHAN_PENDING_XIDS]; int nxids; } OrphanDbSlot;
typedef struct OrphanShm { slock_t lock; OrphanDbSlot slots[ORPHAN_SHM_SLOTS]; } OrphanShm;
typedef struct TrackTriggerC { Oid oid, relid; } TrackTriggerC;
typedef struct TrackTriggerEventC {
	bool called_as_trigger, fired_after, fired_for_row, fired_by_insert, fired_by_update, has_oldtable, hot_new, trig_is_heap_only;
	Oid tg_oid, tg_relid; uint32 trig_blk; uint16 trig_off, _pad0;
	void *tg_relation, *tg_trigtuple, *tg_oldtable; const void *tg_updatedcols;
} TrackTriggerEventC;
typedef struct R3RootsCtx { Relation index, heap; bool found; } R3RootsCtx;
typedef struct R3HeapDead { IndexFetchTableData *scan; TupleTableSlot *slot; BlockNumber nblocks; SiftDirSnapshot *snap; int *ord; MemoryContext scx; } R3HeapDead;
extern uint32_t sift_r3_f1_made_ring_slot(void);
extern void sift_rs_b2_cb_void(uint32 id, void *a, void *b, void *c, uint64 u0, uint64 u1);
extern uint64 sift_rs_b2_cb_u64(uint32 id, void *a, const void *b, int64 i0, uint64 u0, void *c);
extern void sift_rs_b2_ext_cb(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p);
extern void sift_rs_b2_tally_cb(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p);
extern bool sift_rs_b2_fold_dead_cb(ItemPointer tid, void *arg);
static SiftCatMemo track_memo_ring;
static SiftChainRoots r3_rowmemo_hot;
static OrphanShm *orphan_shm_ptr;
static bool orphan_shm_unavail, r3_orphan_worker_owns_slot;
static int r3_my_slot_idx = -1;
static LOCKTAG r3_worker_tag;
static MemoryContext r3_worker_cx;
static void orphan_shm_init(SIFT_DSM_INIT_ARGS) { memset(ptr, 0, sizeof(OrphanShm)); SpinLockInit(&((OrphanShm *) ptr)->lock); }
static OrphanShm *orphan_shm_get(void) { if (!orphan_shm_ptr && !orphan_shm_unavail) { orphan_shm_ptr = sift_dsm_try(ORPHAN_SHM_NAME, sizeof(OrphanShm), orphan_shm_init); orphan_shm_unavail = !orphan_shm_ptr; } return orphan_shm_ptr; }
static void r3_orphan_worker_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	OrphanShm *shm = orphan_shm_get();
	if (!shm || !r3_orphan_worker_owns_slot || r3_my_slot_idx < 0) return;
	SpinLockAcquire(&shm->lock);
	if (shm->slots[r3_my_slot_idx].db == MyDatabaseId && shm->slots[r3_my_slot_idx].worker_pid == MyProcPid) shm->slots[r3_my_slot_idx].worker_pid = shm->slots[r3_my_slot_idx].procno = shm->slots[r3_my_slot_idx].state = 0;
	SpinLockRelease(&shm->lock);
	r3_orphan_worker_owns_slot = false; r3_my_slot_idx = -1;
}
static void r3_gone_xact_cb(XactEvent ev, void *a pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_col_track_gone_xact((int) ev, &_sift_eb)); }
static void r3_rowmemo_reset(XactEvent ev, void *a pg_attribute_unused()) { if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE) r3_rowmemo_hot.roots_read = false; }
static void r3_rowmemo_inval(Datum a pg_attribute_unused(), int cid, uint32 h) { sift_rs_col_rows_memo_inval(cid == INDEXRELID, h); }
bool sift_f1_maint_vac_trunc(Relation i) { return sift_col_options(i)->vacuum_truncate; }
void sift_f1_maint_dv_switched(Relation i) { UnlockPage(i, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock); }
static SiftStepResult r3_worker_step_cb(Oid idx, TimestampTz s pg_attribute_unused(), bool l) { CF_RET(NULL, int, SIFT_STEP_IDLE, sift_rs_maint_worker_step(idx, l, &_cf_o, &_sift_eb)); }
static void r3_dir_mut_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) { sift_rs_b2_cb_void(0, m, d, a, 0, 0); }
static void r3_net_write_cb(Relation idx, SiftWriteTarget *wt, const void *arg) { sift_rs_b2_cb_void(1, idx, wt, (void *) arg, 0, 0); }
static bool r3_mrg_mostly_dead(Relation idx, const SiftSegEntry *e) { return sift_rs_b2_cb_u64(0, idx, e, 0, 0, NULL) != 0; }
static bool r3_reads_wbuf_due(Relation idx) { return sift_rs_b2_cb_u64(1, idx, NULL, 0, 0, NULL) != 0; }
static bool r3_reads_fold_due(Relation idx) { return sift_rs_b2_cb_u64(2, idx, NULL, 0, 0, NULL) != 0; }
static bool r3_heap_dead(const ItemPointerData *tid, void *arg) { R3HeapDead *h = arg; ItemPointerData t = *tid; bool ag = false, ad = false; return (ItemPointerGetBlockNumber(tid) >= h->nblocks) ? true : (table_index_fetch_tuple(h->scan, &t, SnapshotAny, h->slot, &ag, &ad), ad); }
static void r3_str_root_cb(void *arg) {
	R3RootsCtx *c = arg; TupleDesc desc = RelationGetDescr(c->index); IndexInfo *info = BuildIndexInfo(c->index);
	EState *es = CreateExecutorState(); TupleTableSlot *sl = table_slot_create(c->heap, NULL);
	TableScanDesc sc = sift_table_beginscan(c->heap, SnapshotAny, 0, NULL); SiftMemTracker mt; bool found = false; uint64 n = 0;
	sift_mem_init_sub(&mt, "col_roots_verify", CurrentMemoryContext, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	GetPerTupleExprContext(es)->ecxt_scantuple = sl;
	while (!found && table_scan_getnextslot(sc, ForwardScanDirection, sl)) {
		Datum vals[INDEX_MAX_KEYS]; bool nulls[INDEX_MAX_KEYS];
		if ((++n & 255) == 0) sift_mem_assert_within(&mt);
		if ((n & 1023) == 0) sift_vacuum_delay_point();
		FormIndexDatum(info, sl, es, vals, nulls);
		for (int i = 0; !found && i < info->ii_NumIndexAttrs; i++)
			if (TupleDescAttr(desc, i)->atttypid == JSONBOID && !nulls[i]) {
				MemoryContext old = MemoryContextSwitchTo(GetPerTupleMemoryContext(es)); JsonbValue v;
				found = JsonbExtractScalar(&DatumGetJsonbP(vals[i])->root, &v) && v.type == jbvString; MemoryContextSwitchTo(old);
			}
		ResetPerTupleExprContext(es);
	}
	table_endscan(sc), ExecDropSingleTupleTableSlot(sl), FreeExecutorState(es), c->found = found;
}
static bool r3_drop_worker_drop_one_inner(Oid trig_oid, Oid relid, Oid funcoid) {
	volatile bool done = true; SetCurrentStatementStartTimestamp(); StartTransactionCommand();
	SIFT_PG_TRY_QUIET(); {
		SetConfigOption("lock_timeout", ORPHAN_LOCK_TIMEOUT_MS, PGC_SUSET, PGC_S_SESSION); LockRelationOid(relid, AccessExclusiveLock);
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION); PushActiveSnapshot(GetTransactionSnapshot());
		if (sift_rs_b2_cb_u64(3, NULL, NULL, (int64) trig_oid, (uint64) funcoid, NULL) != 0) sift_col_track_delete_trigger(trig_oid);
		PopActiveSnapshot(); CommitTransactionCommand();
	} SIFT_PG_CATCH_QUIET(); {
		MemoryContextSwitchTo(r3_worker_cx); ErrorData *ed = CopyErrorData();
		if (ed->sqlerrcode != ERRCODE_LOCK_NOT_AVAILABLE) PG_RE_THROW();
		FlushErrorState(); FreeErrorData(ed); AbortCurrentTransaction(); SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION); done = false;
	} SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(r3_worker_cx); return done;
}
static bool r3_update_may_move_rows(Relation rel, const Bitmapset *updated) {
	if (rel->rd_rel->relkind != RELKIND_PARTITIONED_TABLE) return false;
	PartitionKey key = RelationGetPartitionKey(rel);
	for (int i = 0; i < key->partnatts; i++) if (get_partition_col_attnum(key, i) == 0 || bms_is_member(get_partition_col_attnum(key, i) - FirstLowInvalidHeapAttributeNumber, updated)) return true;
	PartitionDesc desc = RelationGetPartitionDesc(rel, true);
	for (int i = 0; i < desc->nparts; i++) if (!desc->is_leaf[i]) return true;
	return false;
}
SiftStatus sift_pg_f1_dir_parts_read(void *ptr, const void *snap, uint64 *out_result, void **out_ptr, void **out_snap, SiftErrBuf *err) { CF_TRY(err, *out_ptr = ptr; SiftSegEntry *e = NULL; SiftDirPart *p = NULL; int n = sift_dir_parts_read(*out_ptr, snap, &e, &p); *out_result = (*out_ptr = e, *out_snap = p, (uint64) n)); }
SiftStatus sift_pg_f1_directory_change(void *ptr, void *ma, void *ic, int64 num, int64 num2, bool flag, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = ma ? r3_dir_mut_cb : NULL, .arg = ma, .release = ic, .nrelease = (int) num, .nadd = (int) num2, .immediate = flag, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_col_marks_paid(void *ptr, void *snap, uint64 value, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_marks_paid(ptr, snap, value)); }
SiftStatus sift_pg_f1_maint_bulkdelete_tomb(void *ptr, void *ptr2, void *ptr3, void *ptr4, SiftErrBuf *err) { CF_TRY(err, maint_bulkdelete_tomb(ptr, ptr2, ptr3 ? sift_rs_b2_fold_dead_cb : NULL, ptr3, ptr4)); }
SiftStatus sift_pg_f1_set_locktag_advisory(bool flag, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, SET_LOCKTAG_ADVISORY(r3_worker_tag, MyDatabaseId, 0x51F8, 1, 2); *out_result = LockAcquire(&r3_worker_tag, ExclusiveLock, true, flag) != LOCKACQUIRE_NOT_AVAIL); }
SiftStatus sift_pg_f1_lock_release(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = LockRelease(&r3_worker_tag, ExclusiveLock, true)); }
SiftStatus sift_pg_f1_wal_snapshot_conflict(void *ptr, uint64 newest, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_wal_snapshot_conflict(ptr, InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId) newest))); }
SiftStatus sift_pg_f1_maint_promote_n(void *ps, uint64 v, uint64 v2, void *ptr, int64 n, void *pages, int64 np, int64 n2, uint64 v3, SiftErrBuf *err) { CF_TRY(err, sift_maint_promote_n(ps, v, (uint32) v2, ptr, (int) n, pages, (int) np, "promoted a sealed column segment of", (TimestampTz) n2, v3)); }
SiftStatus sift_pg_f1_maint_inputs(void *ptr, void *p2, int64 n, void *p3, int64 n2, int64 n3, uint64 v, int64 n4, int64 n5, const void *p4, SiftErrBuf *err) { CF_TRY(err, SiftMaintInputs mi = sift_maint_inputs(ptr, p2, (int) n); sift_maint_replace_partitions(ptr, mi.gens, (int) n, p3, (int) n2, mi.release, mi.nrelease, psprintf("merged %d column segments into %d of", (int) n, (int) n2), (TimestampTz) n3, (int64) v, (int) n4, (int) n5, p4)); }
SiftStatus sift_pg_f1_maint_inputs_read(void *ptr, void *p2, int64 n, uint64 *out_result, void **out_ptr, void **out_ptr2, int64 *out_num2, SiftErrBuf *err) { CF_TRY(err, *out_ptr = ptr; *out_ptr2 = p2; SiftMaintInputs mi = sift_maint_inputs(*out_ptr, *out_ptr2, (int) n); *out_result = (*out_ptr = mi.gens, *out_ptr2 = mi.release, *out_num2 = mi.nrelease, mi.bytes)); }
SiftStatus sift_pg_f1_maint_request_worker(void *ptr, int64 k, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_maint_request_worker(ptr, (SiftWorkerKind) k)); }
SiftStatus sift_pg_f1_maint_register_worker(void *ptr, int64 n, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_maint_register_worker(ptr, (SiftWorkerKind) n)); }
SiftStatus sift_pg_f1_maint_worker_connect(uint64 v, void *ec, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_maint_worker_connect((Datum) v, ec)); }
SiftStatus sift_pg_f1_maint_stay_begin(uint64 o, int64 n, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_maint_stay_begin((Oid) o, (SiftWorkerKind) n)); }
SiftStatus sift_pg_f1_maint_worker_stay(uint64 o, int64 s, SiftErrBuf *err) { CF_TRY(err, sift_maint_worker_stay((Oid) o, (TimestampTz) s, r3_worker_step_cb)); }
SiftStatus sift_pg_f1_col_options(void *ptr, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = (sift_col_options(ptr)->vacuum_truncate) ? (sift_maint_space_rounds(ptr, DEBUG1, (uint64) RelationGetNumberOfBlocks((Relation) ptr) * BLCKSZ), 0) : 0); }
SiftStatus sift_pg_f1_worker_ok(void *ptr, int64 n, int64 s, SiftErrBuf *err) { CF_TRY(err, sift_worker_ok(ptr, (SiftJob) n, (TimestampTz) s)); }
SiftStatus sift_pg_f1_maint_enqueue_here(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintReq req = {.db = MyDatabaseId, .rel = RelationGetRelid((Relation) ptr), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT}; SiftMaintEnq enq = sift_maint_enqueue_here(&req);
		if (enq != SIFT_ENQ_UNAVAILABLE) { if (enq != SIFT_ENQ_COALESCED) sift_stat_add(SIFT_STAT_MAINT_ASKS, 1); } else if (sift_maint_register_worker(ptr, SIFT_WK_COL_TRACK)) sift_stat_add(SIFT_STAT_MAINT_ASKS, 1));
}
SiftStatus sift_cpg_col_open_index(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_mops_open(&sift_maint_col_ops, oid, mode)); }
SiftStatus sift_pg_f1_mops_open_maintain(uint64 v, void **out, SiftErrBuf *err) { CF_TRY(err, *out = (void *) sift_mops_open_maintain(&sift_maint_col_ops, (Oid) v)); }
SiftStatus sift_pg_f1_mops_after_seal(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_mops_after_seal(&sift_maint_col_ops, ptr, true)); }
SiftStatus sift_pg_f1_rs_f1_set_made_ring_fn(SiftErrBuf *err) { CF_TRY(err, sift_rs_f1_set_made_ring_fn(sift_r3_f1_made_ring_slot), sift_mops_register(&sift_maint_col_ops)); }
SiftStatus sift_pg_f1_mops_bulkdelete(void *i, void *s, void *cb, void *st, void **out, SiftErrBuf *err) { CF_TRY(err, *out = (void *) sift_mops_bulkdelete(&sift_maint_col_ops, i, s, (IndexBulkDeleteCallback) cb, st)); }
SiftStatus sift_pg_f1_mops_vacuumcleanup(void *i, void *s, void **out, SiftErrBuf *err) { CF_TRY(err, *out = (void *) sift_mops_vacuumcleanup(&sift_maint_col_ops, i, s)); }
SiftStatus sift_pg_f1_mops_promote(void *ptr, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = (uint64) sift_mops_promote(&sift_maint_col_ops, ptr, false, INT_MAX)); }
SiftStatus sift_pg_f1_mops_merge_step(void *idx, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_mops_merge_step(&sift_maint_col_ops, idx, false)); }
SiftStatus sift_pg_f1_mops_cut_free_end(void *idx, SiftErrBuf *err) { CF_TRY(err, sift_mops_cut_free_end(&sift_maint_col_ops, idx)); }
SiftStatus sift_pg_f1_mops_rewrite(void *idx, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = (uint64) (sift_mops_rewrite(&sift_maint_col_ops, idx) >= 0)); }
SiftStatus sift_pg_f1_merge_transaction(int64 workers, void *ptr, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		volatile bool merged = false; int w = (int) workers;
#ifdef SIFT_TESTING
		if (sift_test_col_merge_workers >= 0) w = Min(w, sift_test_col_merge_workers);
#endif
		maint_merge_workers = w; maint_after_build = true;
		PG_TRY(); { merged = sift_mops_rewrite(&sift_maint_col_ops, ptr) > 0; } PG_FINALLY(); { maint_merge_workers = 0; maint_after_build = false; } PG_END_TRY();
		*out_result = merged;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_worker_transaction(uint64 indexoid, void *ptr, void *name, void *ws, int64 kind, uint64 *out_result, SiftErrBuf *err) {
	SIFT_LEAF_TRY(volatile bool failed = false; Oid idx = (Oid) indexoid; MemoryContext cx = ptr; const char *volatile *nm = name;
		PG_TRY(); { sift_rs_b2_cb_void(2, ws, ptr, name, indexoid, (uint64) kind); } PG_CATCH(); { sift_maint_worker_failed("sift_col", idx, *nm, cx); failed = true; } PG_END_TRY(); *out_result = failed;);
}
SiftStatus sift_pg_f1_try_open_index(uint64 oid, int64 lockmode, void **out, SiftErrBuf *err) { CF_TRY(err, *out = (void *) sift_try_open_index((Oid) oid, (LOCKMODE) lockmode)); }
SiftStatus sift_pg_f1_wt_publish(void *ptr, void *fresh, void *wt, void *rel_p, int64 nrel, SiftErrBuf *err) { CF_TRY(err, SiftMaintSwitch swd = {.old = ptr, .nold = 1, .neu = fresh}; sift_wt_publish(wt, &(SiftDirChange){.fn = sift_maint_switch_segments, .arg = &swd, .nadd = 1, .release = rel_p, .nrelease = (int) nrel, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_wt_pace_worker(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_wt_pace_worker(ptr)); }
SiftStatus sift_pg_f1_store_free_stats(void *ptr, uint64 *out, int64 *n, int64 *n2, int64 *n3, int64 *n4, SiftErrBuf *err) { CF_TRY(err, SiftFreeStats fs = sift_store_free_stats(ptr); *out = (*n = fs.blocks, *n2 = fs.reusable, *n3 = fs.records, *n4 = sift_col_index_defs(ptr)->ncols, (uint64) (uintptr_t) sift_simd_level_name(sift_cpu.active))); }
SiftStatus sift_pg_f1_store_extent_map(void *ptr, bool flag, void *rs, SiftErrBuf *err) { CF_TRY(err, sift_store_extent_map(ptr, flag ? sift_rs_b2_tally_cb : sift_rs_b2_ext_cb, rs)); }
SiftStatus sift_pg_f1_col_leaf_path(void *p2, void *p3, void **o1, void **o4, SiftErrBuf *err) { CF_TRY(err, *o1 = (void *) sift_col_leaf_path(RelationGetDescr((Relation) p2), p3), *o4 = (void *) sift_col_leaf_type(RelationGetDescr((Relation) p2), p3)); }
SiftStatus sift_pg_f1_col_leaf_stats(void *ptr, uint64 *out, SiftErrBuf *err) { CF_TRY(err, const SiftColLeafStats *ls = sift_col_leaf_stats(ptr, false); bool fl = false; for (int k = 0; k < sift_col_index_defs(ptr)->ncols; k++) fl |= ls[k].has_ovf; *out = fl); }
SiftStatus sift_pg_f1_inspect_expect(uint64 relid, const char *bm25_use, Relation *out, SiftErrBuf *err) { CF_TRY(err, sift_inspect_expect((Oid) relid, "sift_col", bm25_use); Relation idx = sift_mops_open(&sift_maint_col_ops, (Oid) relid, AccessShareLock); *out = (sift_check_inspect(RelationGetRelid(idx)), idx)); }
SiftStatus sift_pg_f1_require_writable(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_require_writable(ptr)); }
SiftStatus sift_pg_f1_pgstat_fetch_stat_tabentry(void *ptr, uint64 *out, int64 *n, int64 *n2, int64 *n3, SiftErrBuf *err) {
	CF_TRY(err, Relation heap = ptr; const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(RelationGetRelid(heap));
		if (tab) { const StdRdOptions *opt = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID ? (StdRdOptions *) heap->rd_options : NULL;
			int base = opt && opt->autovacuum.vacuum_threshold >= 0 ? opt->autovacuum.vacuum_threshold : autovacuum_vac_thresh;
			double sc = opt && opt->autovacuum.vacuum_scale_factor >= 0 ? opt->autovacuum.vacuum_scale_factor : autovacuum_vac_scale;
			*n = Max(tab->last_vacuum_time, tab->last_autovacuum_time), *n2 = (int64) Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0), *n3 = (int64) (base + sc * Max(tab->live_tuples, 0)); }
		*out = tab != NULL);
}
SiftStatus sift_pg_f1_merge_pick(void *ptr, void *p2, bool f, void *p3, uint64 *out, SiftErrBuf *err) { CF_TRY(err, SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(ptr)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead}; *out = (uint64) sift_merge_pick(ptr, &pol, p2, f, p3)); }
SiftStatus sift_pg_f1_merge_pick_dead(void *ptr, void *p2, void *p3, uint64 *out, SiftErrBuf *err) { CF_TRY(err, SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(ptr)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead}; *out = (uint64) sift_merge_pick_dead(ptr, &pol, p2, p3)); }
SiftStatus sift_pg_f1_merge_policy(void *ptr, void **out, SiftErrBuf *err) { CF_TRY(err, SiftMergePolicy *hp = palloc(sizeof(SiftMergePolicy)); *hp = (SiftMergePolicy){.tier_base = (uint64) sift_col_options(ptr)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead}; *out = hp); }
SiftStatus sift_pg_f1_cwbuf_decoded(void *idx, void *meta, uint64 g, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_cwbuf_decoded(idx, meta, g)); }
SiftStatus sift_pg_f1_scans_paid(void *p, void *p2, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_scans_paid(p, p2)); }
SiftStatus sift_pg_f1_scans_note(void *p, void *src, SiftErrBuf *err) { CF_TRY(err, sift_scans_note(p, sift_col_source_meta(src))); }
SiftStatus sift_pg_f1_reads_flush(void *p, SiftErrBuf *err) { CF_TRY(err, sift_reads_flush(p, r3_reads_wbuf_due, r3_reads_fold_due, NULL)); }
SiftStatus sift_pg_f1_run_in_subxact(void *ptr, void *heap, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, R3RootsCtx ctx = {ptr, heap, true}; ErrorData *e = sift_run_in_subxact(r3_str_root_cb, &ctx, NULL, NULL, 0);
		if (e) { ereport(LOG, (errmsg("sift_col index \"%s\": the string roots of its documents could not be looked for: %s", RelationGetRelationName((Relation) ptr), e->message))); FreeErrorData(e); *out = 1; } else *out = ctx.found);
}
SiftStatus sift_pg_f1_table_index_fetch_begin(void *heap, uint64 *out, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out = (*out_ptr = (void *) r3_heap_dead, (uint64) (uintptr_t) sift_table_index_fetch_begin(heap))); }
SiftStatus sift_pg_f1_run_step(void *idx, void *step, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = (uint64) run_step(idx, false, r3_net_write_cb, step)); }
SiftStatus sift_pg_f1_fill_wait(SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(sift_test_phase_wait(SIFT_TEST_PHASE_COL_FILL)); }
SiftStatus sift_pg_f1_merge_panic(SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(elog(PANIC, "sift test: the merge stops before the segments replace the old ones")); }
SiftStatus sift_pg_f1_refresh_gate(bool flag, SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(if (sift_test_col_merge_panic && flag) elog(PANIC, "sift test: the merge stops before the segments replace the old ones"); else if (sift_test_col_refresh_sleep_ms > 0) { pg_usleep(sift_test_col_refresh_sleep_ms * 1000L); CHECK_FOR_INTERRUPTS(); }); }
SiftStatus sift_pg_f1_rollup_gate(SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(if (sift_test_col_rollup_panic_armed || sift_test_col_merge_panic) elog(PANIC, "sift test: the merge stops before the segments replace the old ones"); else { if (sift_test_col_merge_error) ereport(ERROR, (errcode(sift_test_col_merge_error == 2 ? ERRCODE_ADMIN_SHUTDOWN : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift test: the merge stops before the new segment replaces the old ones"))); if (sift_test_col_refresh_sleep_armed > 0) pg_usleep(sift_test_col_refresh_sleep_armed * 1000L); }); }
SiftStatus sift_pg_f1_clear_point(SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(SIFT_CLEAR_TEST_POINT()); }
SiftStatus sift_pg_f1_track_gate(int64 k, SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(sift_test_hold(k == 0 ? sift_test_col_track_gate : sift_test_col_track_decided_gate)); }
SiftStatus sift_pg_f1_delete_wait(SiftErrBuf *err) { SIFT_TEST_LEAF_TRY(sift_test_phase_wait(SIFT_TEST_PHASE_COL_DELETE)); }
SiftStatus sift_pg_f1_orphan_gate(uint64 *out, SiftErrBuf *err) { SiftStatus status; SIFT_HOST_TRY(err, status) { *out = 0;
#ifdef SIFT_TESTING
	SIFT_TEST_GATE(sift_test_drop_gate, 9); SIFT_TEST_MUTANT(2, *out = 1);
#endif
} SIFT_HOST_CATCH(); return status; }
void sift_pg_f1_test_mutant(bool *armed) { *armed = false; SIFT_TEST_MUTANT(3, *armed = true); }
SiftStatus sift_pg_f1_private_relation(void *ptr, bool flag, void *cx, uint64 *out, void **op, void **ocx, void **op2, void **op3, void **op4, void **op5, int64 *n, int64 *n2, int64 *n3, bool *f, bool *f2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*op = ptr; *f = flag; *ocx = cx; const SiftColRel *r = *f ? sift_col_rel_private(*op, *ocx) : sift_col_rel(*op); /* check-memory: allow no lock or catalog read before last use */
		*out = (*op = (void *) r, *ocx = (void *) r->schema, *op2 = (void *) r->f1->policy, *op3 = (void *) &r->f1->pagg, *op4 = (void *) r->f1->cut, *op5 = (void *) r->scope_leaf, *n = r->f1->ncut, *n2 = r->nscope, *n3 = r->f1->nconn, *f = sift_col_key_cut(r), *f2 = r->track, (uint64) (uintptr_t) r->scope_cols););
}
SiftStatus sift_pg_f1_relation_info(void *ptr, void *old_rel, int64 *n, void **op2, bool *f, int64 *n2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftColRel *r = sift_col_rel(ptr); int cl = sift_col_int_cut_leaf(r); *n = cl; if (cl >= 0) { const SiftColDef *d = &r->schema->cols[cl]; *op2 = (void *) d, *f = r->name[d->attno], *n2 = sift_col_index_attno_in(ptr, d->attno, old_rel); });
}
SiftStatus sift_pg_f1_track_info(void *ptr, void *heap, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Relation idx = ptr; SiftColRel *r = sift_col_rel(idx); AttrNumber key = r->rowkey ? idx->rd_index->indkey.values[r->rowkey_attno - 1] : InvalidAttrNumber; *out = key == InvalidAttrNumber || (sift_col_row_key_notnull(heap, key) && OidIsValid(sift_col_row_key_unique(heap, key))););
}
SiftStatus sift_pg_f1_col_track_made_before(void *snap, bool own, uint64 idx, uint64 bx, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = ((Snapshot) snap)->snapshot_type == SNAPSHOT_MVCC && (own ? sift_col_track_made_before((Oid) idx, snap) : !XidInMVCCSnapshot((TransactionId) bx, snap))); }
SiftStatus sift_pg_f1_slot_getsomeattrs(void *slot, int64 upto, int64 cut_att, void *cut_def, bool cut_name, bool *f, int64 *n, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = slot; bool nl = false; SiftColValue v; slot_getsomeattrs(sl, Max((AttrNumber) upto, (AttrNumber) cut_att)); Datum key = slot_getattr(sl, (AttrNumber) cut_att, &nl); *f = nl; if (!nl) sift_col_datum_values(cut_def, key, cut_name, &v), *n = v.v.i);
}
SiftStatus sift_pg_f1_track_hash(uint64 idx, uint64 *out, uint64 *v, uint64 *v2, SiftErrBuf *err) { CF_TRY(err, *out = (sift_xact_touch(), (*v = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid) idx)), *v2 = GetSysCacheHashValue1(INDEXRELID, ObjectIdGetDatum((Oid) idx)), sift_col_track_index_live((Oid) idx)))); }
SiftStatus sift_pg_f1_item_pointer_set(void *ptr, void *tg_rel, bool hot, uint64 blk, uint64 off, bool trig_is_heap_only, void *tg_tuple, uint64 *out, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		Relation idx = ptr, tg = tg_rel;
		if (!hot) { ItemPointerData tid; ItemPointerSet(&tid, (BlockNumber) blk, (OffsetNumber) off);
			if (trig_is_heap_only
#ifdef SIFT_TESTING
				&& !sift_test_no_chain_root
#endif
			) ItemPointerSetOffsetNumber(&tid, sift_chain_root(&r3_rowmemo_hot, tg, &tid));
			sift_col_tomb_hold_tid(idx, &tid); }
		*out = ((!hot || RelationGetIndexPredicate(idx) == NIL) && sift_conn_journal_on(idx)) ? (sift_conn_ended_row(idx, tg, tg_tuple, hot), 0) : 0;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_col_row_key_attno(void *ptr, void *p2, void *old_rel, void *upd, bool fbu, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, Relation idx = ptr, heap = p2, oldr = old_rel; AttrNumber oatt = sift_col_row_key_attno(idx, oldr);
		*out = fbu && upd != NULL && !bms_is_member(oatt - FirstLowInvalidHeapAttributeNumber, upd) && (heap->trigdesc == NULL || !heap->trigdesc->trig_update_before_row) && RelationGetIndexPredicate(idx) == NIL && sift_col_updates_supersede() && !r3_update_may_move_rows(oldr, upd));
}
SiftStatus sift_pg_f1_rowmemo_reset(SiftErrBuf *err) { CF_TRY(err, sift_xact_touch(), sift_xact_callback(r3_rowmemo_reset, NULL), sift_syscache_register(RELOID, r3_rowmemo_inval, (Datum) 0), sift_syscache_register(INDEXRELID, r3_rowmemo_inval, (Datum) 0)); }
SiftStatus sift_pg_f1_phase_visit(bool c, uint64 h, SiftErrBuf *err) { CF_TRY(err, sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count)); sift_drop_stats.events++; if (!c) sift_keystore_note_drop((Oid) h); else { sift_drop_stats.deferred++; sift_xact_keep_for_statement(r3_gone_xact_cb); }); }
SiftStatus sift_pg_f1_xact_callback(uint64 *out, int64 *n, SiftErrBuf *err) { CF_TRY(err, sift_xact_callback(r3_gone_xact_cb, NULL); *out = IsTransactionState() ? (*n = (int64) GetCurrentStatementStartTimestamp(), sift_xact_keep_for_statement(r3_gone_xact_cb), 1) : (*n = 0, 0)); }
SiftStatus sift_pg_f1_shm_register_before_exit(SiftErrBuf *err) { CF_TRY(err, sift_shm_register_before_exit(r3_orphan_worker_exit, (Datum) 0)); }
SiftStatus sift_pg_f1_drop_worker_drop_one_inner(uint64 t, uint64 r, uint64 f, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = r3_drop_worker_drop_one_inner((Oid) t, (Oid) r, (Oid) f)); }
SiftStatus sift_pg_f1_host_oid_scan_begin(uint64 v, uint64 hf_u, bool flag, void *wcx, uint64 *out, void **op, SiftErrBuf *err) {
	CF_TRY(err, Oid funcoid = (Oid) v, hf = (Oid) hf_u; Relation trel;
		SysScanDesc sc = OidIsValid(hf) ? sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, hf, &trel) : (trel = table_open(TriggerRelationId, AccessShareLock), systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL));
		HeapTuple tp; List *l = NIL;
		while (HeapTupleIsValid(tp = systable_getnext(sc))) { Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp); if (tg->tgfoid == funcoid && (!flag || !OidIsValid(sift_col_track_trigger_index(tg->oid)))) { TrackTriggerC *t = palloc(sizeof(TrackTriggerC)); *t = (TrackTriggerC){tg->oid, tg->tgrelid}; l = lappend(l, t); } }
		systable_endscan(sc), table_close(trel, AccessShareLock);
		int n = list_length(l), i = 0; TrackTriggerC *arr = n > 0 ? MemoryContextAlloc(wcx ? (MemoryContext) wcx : CurrentMemoryContext, mul_size((Size) n, sizeof(TrackTriggerC))) : NULL;
		foreach_ptr(TrackTriggerC, t, l) arr[i++] = *t; *out = (*op = arr, (uint64) n));
}
void sift_pg_f1_catmemo_begin(uint64 *out) { *out = sift_catmemo_begin(&track_memo_ring); }
void sift_pg_f1_catmemo_valid(uint64 g, uint64 *out) { *out = sift_catmemo_valid(&track_memo_ring, g); }
void sift_pg_f1_catmemo_slot(uint64 *out) { *out = (uint64) SIFT_CATMEMO_SLOT(track_memo_ring, 8); }
void sift_pg_f1_orphan_shm_get(void **out) { *out = (void *) orphan_shm_get(); }
void sift_pg_f1_worker_slot(bool flag, int64 idx) { r3_orphan_worker_owns_slot = flag; r3_my_slot_idx = (int) idx; }
void sift_pg_f1_worker_context(void *cur_cx) { r3_worker_cx = cur_cx; }
void sift_pg_f1_worker_cleanup(void **out) { r3_orphan_worker_exit(0, (Datum) 0); *out = (void *) r3_worker_cx; }
void sift_pg_f1_rows_test_no_track(uint64 *out, bool *f1, bool *f2, bool *f3, bool *f4) {
#ifdef SIFT_TESTING
	*f1 = sift_test_no_track, *f2 = sift_test_no_supersede, *f3 = sift_test_col_record_partitions, *f4 = sift_test_col_net;
#else
	*f1 = *f2 = false, *f3 = *f4 = true;
#endif
	*out = 0;
}
bool sift_col_maint_make_room(Relation index) { return sift_mops_make_room(&sift_maint_col_ops, index); }
PGDLLEXPORT Datum sift_col_repair(PG_FUNCTION_ARGS) { CF_RET(NULL, Datum, (Datum) 0, sift_rs_col_maint_sql(3, fcinfo, &_cf_o, &_sift_eb)); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_drop_stats);
Datum sift_test_col_drop_stats(PG_FUNCTION_ARGS) {
	const SiftDropStats *s = &sift_drop_stats; TupleDesc desc;
	Datum v[] = {Int64GetDatum(s->events), Int64GetDatum(s->owners), Int64GetDatum(s->deferred), Int64GetDatum(s->unique_heaps), Int64GetDatum(s->cleanups), Int64GetDatum(s->runs), Int64GetDatum(s->temp_read), Int64GetDatum(s->temp_written), Int64GetDatum(s->queued + sift_rs_col_track_concurrent_valid()), Int64GetDatum(s->peak_bytes)};
	bool nl[lengthof(v)] = {false}; SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (PG_GETARG_BOOL(0)) sift_drop_stats = (SiftDropStats){.queued = s->queued};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, nl)));
}
#endif
void sift_col_f1_unpack_trigger(FunctionCallInfo fcinfo, TrackTriggerEventC *ev);
void sift_col_f1_unpack_trigger(FunctionCallInfo fcinfo, TrackTriggerEventC *ev) {
	TriggerData *td = CALLED_AS_TRIGGER(fcinfo) ? (TriggerData *) fcinfo->context : NULL; *ev = (TrackTriggerEventC){0};
	if (td) {
		*ev = (TrackTriggerEventC){.called_as_trigger = true, .fired_after = TRIGGER_FIRED_AFTER(td->tg_event), .fired_for_row = TRIGGER_FIRED_FOR_ROW(td->tg_event), .fired_by_insert = TRIGGER_FIRED_BY_INSERT(td->tg_event), .fired_by_update = TRIGGER_FIRED_BY_UPDATE(td->tg_event), .has_oldtable = td->tg_oldtable != NULL, .hot_new = TRIGGER_FIRED_FOR_ROW(td->tg_event) && TRIGGER_FIRED_BY_UPDATE(td->tg_event) && td->tg_newtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data), .trig_is_heap_only = TRIGGER_FIRED_FOR_ROW(td->tg_event) && td->tg_trigtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data), .tg_oid = td->tg_trigger->tgoid, .tg_relid = RelationGetRelid(td->tg_relation), .tg_relation = td->tg_relation, .tg_trigtuple = td->tg_trigtuple, .tg_oldtable = td->tg_oldtable, .tg_updatedcols = td->tg_updatedcols};
		if (ev->fired_for_row && td->tg_trigtuple != NULL && ItemPointerIsValid(&td->tg_trigtuple->t_self)) { ev->trig_blk = ItemPointerGetBlockNumber(&td->tg_trigtuple->t_self); ev->trig_off = ItemPointerGetOffsetNumber(&td->tg_trigtuple->t_self); }
	}
}
