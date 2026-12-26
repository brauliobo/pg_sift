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

#include "agg/cost/card_est.h"
#include "agg/engine.h"
#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/f1/build.h"
#include "col/f1/order/bound.h"
#include "col/f1/pagg.h"
#include "col/f1/reader.h"
#include "col/f1/rel_ops.h"
#include "col/f1/scan/int.h"
#undef corrupt
#include "col/f1/seg/int.h"
#include "col/f1/src_exec.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "col/f1/wbuf/int.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "core/alloc_simd.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/damage.h"
#include "core/explain.h"
#include "core/extlock.h"
#include "core/f1/dirpart.h"
#undef corrupt
#include "core/f1/freelist/int.h"
#include "core/f1/lane.h"
#include "core/f1/live/live.h"
#include "core/f1/store/int.h"
#include "core/f1/tomb/int.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/test_guc.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "core/waits.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"
#include "table/dispatch.h"
#include "table/f1/cost.h"
#include "table/f1/rel.h"
#include "table/f1/scan_int.h"
#include "table/f1/table.h"
#include "table/f1/vacuum/int.h"
#include "table/fetch_price.h"

#define EDIT_FRAGS 11

typedef struct SiftF1PgArgs
{
	void	   *p[6];
	uint64		u[6];
	int64		i[4];
	uint32		n[4];
	bool		b[4];
} SiftF1PgArgs;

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
void		sift_f1_pg_query(uint32 op, SiftF1PgArgs *a);
SiftStatus	sift_f1_pg_op(uint32 op, SiftF1PgArgs *a, SiftErrBuf *err);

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


/* ---- Throwing flat PG leaf ops (all inside ONE SIFT_HOST_TRY) ---- */

static void
f1_pg_buf_op(uint32 op, SiftF1PgArgs *a)
{
	if (op == 1)
		CHECK_FOR_INTERRUPTS();
	else if (op == 2)
		a->n[0] = RelationGetNumberOfBlocks((Relation) a->p[0]);
	else if (op == 3)
	{
		Relation	rel = (Relation) a->p[0];
		BlockNumber blk = a->n[0];
		Buffer		b = blk == InvalidBlockNumber ? (Buffer) a->i[1]
			: a->i[0] == 0 ? ReadBuffer(rel, blk)
			: a->i[0] == 1 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, sift_maint_ring)
			: a->i[0] == 2 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_ZERO_AND_LOCK, sift_maint_ring)
			: a->i[0] == 3 ? ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, NULL)
			: ReleaseAndReadBuffer((Buffer) a->i[1], rel, blk);

		if (a->n[1] == 1)
			LockBuffer(b, BUFFER_LOCK_SHARE);
		else if (a->n[1] == 2)
			LockBuffer(b, BUFFER_LOCK_EXCLUSIVE);
		else if (a->n[1] == 3)
			a->b[0] = ConditionalLockBuffer(b);
		a->i[0] = (int64) b;
		a->p[1] = BufferGetPage(b);
		a->n[2] = BufferGetBlockNumber(b);
	}
	else if (op == 4)
	{
		if (a->n[0] == 0)
			*(SiftXlog *) a->p[1] = sift_xlog_start((Relation) a->p[0]);
		else if (a->n[0] == 1)
			a->p[2] = sift_xlog_register((SiftXlog *) a->p[1], (Buffer) a->i[0], (int) a->i[1]);
		else if (a->n[0] == 2)
			sift_xlog_finish((SiftXlog *) a->p[1]);
		else if (a->n[0] == 3)
			sift_xlog_abort((SiftXlog *) a->p[1]);
		else if (a->n[0] == 4)
			sift_log_pages((Relation) a->p[0], (Buffer *) a->p[1], (Page *) a->p[2], (int) a->i[0]);
		else if (a->n[0] == 5)
			XLogFlush(a->b[0] ? (XLogRecPtr) a->u[0] : GetXLogInsertEndRecPtr());
		else if (a->n[0] == 6)
		{
			Buffer		b = sift_extend_zeroed_to((Relation) a->p[0], a->n[1]);

			a->i[0] = (int64) b;
			a->p[1] = BufferGetPage(b);
		}
		else if (a->n[0] == 7)
		{
			Relation	rel = (Relation) a->p[0];
			SharedInvalidationMessage m = {.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(rel)}};

			if (!a->b[1])
			{
				if (a->b[0])
					SIFT_SPACE_TEST_POINT(3);
				RelationTruncate(rel, a->n[1]);
			}
			SendSharedInvalidMessages(&m, 1);
			LocalExecuteInvalidationMessage(&m);
		}
		else if (a->n[0] == 8)
		{
			SiftPageEdit ed[3];
			char		cb[BLCKSZ];
			char		hb_b[BLCKSZ];
			Buffer		cur = (Buffer) a->i[0];
			Buffer		nb = (Buffer) a->i[1];
			Buffer		hb = (Buffer) a->i[2];
			SiftWbufHeaderData *hd = SiftLaneHdr(BufferGetPage(hb));
			SiftLaneFill fill = (SiftLaneFill) a->p[1];

			sift_f1_page_edit_begin_raw(&ed[0], cur, cb, ((PageHeader) BufferGetPage(cur))->pd_lower);
			sift_page_edit_begin(&ed[1], nb, SIFT_PAGE_DATA_OFFSET);
			sift_f1_page_edit_begin_raw(&ed[2], hb, hb_b, ((PageHeader) BufferGetPage(hb))->pd_lower);
			SiftLaneHead(ed[0].page)->next = BufferGetBlockNumber(nb);
			sift_lane_init_page(ed[1].page, (Size) a->u[0]);
			hd->lanes[a->n[1]].tail = BufferGetBlockNumber(nb);
			hd->lanes[a->n[1]].npages++;
			a->b[0] = sift_lane_npages(hd) >= a->n[2];
			if (fill != NULL)
				fill(ed[0].page, ed[1].page, ed[2].page, a->p[2]);
			sift_page_edit_end((Relation) a->p[0], ed, 3);
		}
		else if (a->n[0] == 9)
		{
			SiftPageEdit ed;

			sift_page_edit_begin(&ed, (Buffer) a->i[0], SIFT_PAGE_DATA_OFFSET);
			sift_page_edit_extra(&ed, (Size) a->u[0], (Size) a->u[1]);
			memcpy((char *) ed.page + a->u[0], a->p[1], (Size) a->u[1]);
			sift_page_edit_end((Relation) a->p[0], &ed, 1);
		}
		else if (a->n[0] == 10)
		{
			SiftPageEdit ed[2];

			sift_tomb_edit((const SiftTombAppend *) a->p[1], (const SiftTomb *) a->p[2], ed);
			sift_page_edit_end((Relation) a->p[0], ed, 2);
		}
	}
	else if (op == 5)
	{
		if (a->n[0] == 0)
			LockPage((Relation) a->p[0], a->n[1], a->b[0] ? ExclusiveLock : ShareLock);
		else if (a->n[0] == 1)
			a->b[1] = ConditionalLockPage((Relation) a->p[0], a->n[1], a->b[0] ? ExclusiveLock : ShareLock);
		else if (a->n[0] == 2)
			a->b[1] = ConditionalLockRelation((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 3)
			a->b[1] = ConditionalLockRelationOid((Oid) a->n[1], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 4)
			sift_wait(SIFT_WAIT_TAIL_LOCK, (int) a->i[0]);
		else if (a->n[0] == 5)
			a->n[1] = sift_wt_reserve((SiftWriteTarget *) a->p[0], a->n[2]);
		else if (a->n[0] == 6)
			a->n[1] = sift_wt_reserve_below((SiftWriteTarget *) a->p[0], a->n[2], a->n[3], (BlockNumber) a->u[0], &a->n[0]);
		else if (a->n[0] == 7)
			sift_wt_release((SiftWriteTarget *) a->p[0], &(SiftExtent) {a->n[1], a->n[2]}, 1);
		else if (a->n[0] == 8)
			sift_wt_put_page((SiftWriteTarget *) a->p[0], a->n[1], (Page) a->p[1]);
		else if (a->n[0] == 9)
			sift_wt_finish((SiftWriteTarget *) a->p[0]);
		else if (a->n[0] == 10)
			sift_wt_publish((SiftWriteTarget *) a->p[0], (const SiftDirChange *) a->p[1]);
		else if (a->n[0] == 11)
			a->p[1] = sift_wt_begin((Relation) a->p[0], (SiftWriteMode) a->n[1]);
		else if (a->n[0] == 12)
			a->u[0] = U64FromFullTransactionId(sift_horizon((Relation) a->p[0]));
		else if (a->n[0] == 13)
			(void) sift_wal_snapshot_conflict((Relation) a->p[0], a->n[1], FullTransactionIdFromU64(a->u[0]));
		else if (a->n[0] == 14)
			a->u[0] = U64FromFullTransactionId(GetTopFullTransactionId());
		else if (a->n[0] == 15)
			sift_spool_rewind((SiftSpool *) a->p[0]);
		else if (a->n[0] == 16)
			sift_spool_read((SiftSpool *) a->p[0], a->p[1], (Size) a->u[0]);
	}
}

static void
f1_pg_tomb_cb_op(uint32 op, SiftF1PgArgs *a)
{
	if (op == 10)
	{
		if (a->n[0] == 0)
		{
			void	  **slot = (void **) a->p[0];

			if (*slot == NULL)
			{
				HASHCTL		ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(HotLink), .hcxt = (MemoryContext) a->p[1]};

				*slot = hash_create("sift_table chain members", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			}
			((HotLink *) hash_search((HTAB *) *slot, &a->u[0], HASH_ENTER, NULL))->pred = a->u[1];
		}
		else if (a->n[0] == 1)
		{
			HTAB	   *hm = (HTAB *) a->p[0];
			HASH_SEQ_STATUS sc;
			HotLink    *l;
			uint32		n = 0;
			HotLink    *links = palloc(hash_get_num_entries(hm) * sizeof(HotLink));

			hash_seq_init(&sc, hm);
			while ((l = hash_seq_search(&sc)) != NULL)
				links[n++] = *l;
			hash_destroy(hm);
			a->p[1] = links;
			a->n[1] = n;
		}
		else if (a->n[0] == 2)
			a->p[1] = sift_regrow_to((MemoryContext) a->p[0], a->p[1], (Size) a->u[0]);
		else if (a->n[0] == 3)
		{
			SiftTombLog *t = (SiftTombLog *) a->p[0];

			t->cleanup = (MemoryContextCallback) {.func = tomb_close_runs, .arg = t};
			MemoryContextRegisterResetCallback(t->cxt, &t->cleanup);
		}
		else if (a->n[0] == 4)
		{
			TombSyncBatchScope *sc = palloc0(sizeof(*sc));
			MemoryContext old = CurrentMemoryContext;

			sc->bcx = AllocSetContextCreate(CurrentMemoryContext, "sift tomb sync batch", ALLOCSET_SMALL_SIZES);
			sift_mem_init_sub(&sc->mt, "tomb_sync_batch", sc->bcx, true, (Size) (a->u[0] + 16 * 1024));
			MemoryContextSwitchTo(sc->bcx);
			a->p[1] = palloc((Size) a->n[1] * sizeof(SiftTomb));
			MemoryContextSwitchTo(old);
			a->p[0] = sc;
		}
		else if (a->n[0] == 5)
			a->p[1] = sift_regrow_to(((TombSyncBatchScope *) a->p[0])->bcx, a->p[1], sift_alloc_bytes((Size) a->n[1], sizeof(SiftTomb)));
		else if (a->n[0] == 6)
		{
#ifdef SIFT_TESTING
			sift_mem_assert_within(&((TombSyncBatchScope *) a->p[0])->mt);
#endif
		}
	}
	else if (op == 11)
	{
		TransactionId xid = (TransactionId) a->n[1];

		if (a->n[0] == 0)
		{
			if (!TransactionIdIsNormal(xid))
				a->b[0] = a->b[1] = TransactionIdIsValid(xid);
			else
			{
				LWLockAcquire(XactTruncationLock, LW_SHARED);
#ifdef SIFT_TESTING
				a->b[0] = !(sift_test_clog_horizon != 0 && TransactionIdPrecedes(xid, (TransactionId) sift_test_clog_horizon)) &&
					!TransactionIdPrecedes(xid, TransamVariables->oldestClogXid) && !TransactionIdFollowsOrEquals(xid, ReadNextTransactionId());
#else
				a->b[0] = !TransactionIdPrecedes(xid, TransamVariables->oldestClogXid) && !TransactionIdFollowsOrEquals(xid, ReadNextTransactionId());
#endif
				a->b[1] = a->b[0] && TransactionIdDidCommit(xid);
				LWLockRelease(XactTruncationLock);
			}
		}
		else if (a->n[0] == 1)
			a->b[0] = TransactionIdIsInProgress(xid);
		else if (a->n[0] == 2)
			a->b[0] = TransactionIdDidCommit(xid);
		else if (a->n[0] == 3)
			a->b[0] = sift_vis_removable_xid(((Snapshot) a->p[0])->vistest, xid);
	}
	else if (op == 12)
	{
		if (a->n[0] == 0)
			a->b[0] = ((bool (*) (void *, Page)) a->p[0]) (a->p[1], (Page) a->p[2]);
		else if (a->n[0] == 1)
			((void (*) (void *, Page, BlockNumber)) a->p[0]) (a->p[1], (Page) a->p[2], a->n[1]);
		else if (a->n[0] == 2)
			a->i[0] = ((SiftLaneCollect) a->p[0]) (a->p[1], (Page) a->p[2], (Size *) a->p[3], (ItemPointerData *) a->p[4]);
		else if (a->n[0] == 3)
			a->b[0] = ((IndexBulkDeleteCallback) a->p[0]) ((ItemPointerData *) a->p[1], a->p[2]);
		else if (a->n[0] == 4)
			((SiftLaneFlag) a->p[0]) ((Page) a->p[1], (Size) a->u[0]);
		else if (a->n[0] == 5)
			a->b[0] = ((bool (*) (Relation, const SiftSegEntry *)) a->p[0]) ((Relation) a->p[1], (const SiftSegEntry *) a->p[2]);
		else if (a->n[0] == 6)
			a->b[0] = ((bool (*) (Relation)) a->p[0]) ((Relation) a->p[1]);
		else if (a->n[0] == 7)
			((SiftLaneLinkFill) a->p[0]) ((Page) a->p[1], (Page) a->p[2], a->p[3]);
		else if (a->n[0] == 8)
			a->b[0] = a->n[1] > 1 ? (!a->p[1] || ((SiftTombKeepDv) a->p[1]) ((SiftTomb *) a->p[2], a->n[1], a->p[3])) : ((SiftTombKeep) a->p[0]) ((SiftTomb *) a->p[2], a->p[3]);
		else if (a->n[0] == 9)
			((SiftRelocatePage) a->p[0]) ((Page) a->p[1], (const SiftRelocMap *) a->p[2]);
		else if (a->n[0] == 10)
			a->b[0] = ((SiftMetaMutator) a->p[0]) ((SiftMetaPageData *) a->p[1], a->p[2]);
		else if (a->n[0] == 11)
			sift_dirpart_mutate((SiftDirParts *) a->p[0], (const SiftDirChange *) a->p[1], (SiftMetaPageData *) a->p[2], (SiftDirectoryData *) a->p[3], (Page) a->p[4]);
		else if (a->n[0] == 12)
			a->b[0] = ((SiftFreeListVisit) a->p[0]) (a->n[1], (const SiftFreeListData *) a->p[1], a->p[2]);
		else if (a->n[0] == 13)
		{
			static const StepFn fns[4] = {space_move_tramp, space_shift_tramp, space_shrink_tramp, space_chain_tramp};

			a->b[0] = run_step((Relation) a->p[0], false, fns[a->n[1] & 3], a->p[1]) == SIFT_STEP_DONE;
		}
	}
	else if (op == 13)
	{
		Relation	rel = (Relation) a->p[0];
		const char *m = (const char *) a->p[1];
		const char *d = (const char *) a->p[2];
		const char *h = (const char *) a->p[3];

		if (a->n[0] == 0)
			SIFT_DAMAGE_DATA(rel, errmsg("%s", m), d ? errdetail("%s", d) : 0);
		else if (a->n[0] == 1)
			SIFT_DAMAGE_INDEX(rel, errmsg("%s", m), d ? errdetail("%s", d) : 0, h ? errhint("%s", h) : 0);
		else if (a->n[0] == 2)
			SIFT_SEG_CORRUPT(rel, a->u[0], "%s", m);
		else if (a->n[0] == 3)
			SIFT_CORRUPT(rel, "%s", m);
		else if (a->n[0] == 4)
			ereport((int) a->i[0], (a->n[1] ? errcode((int) a->n[1]) : 0, errmsg("%s", m), d ? errdetail("%s", d) : 0, h ? errhint("%s", h) : 0));
		else if (a->n[0] == 5)
			a->p[1] = (void *) quote_literal_cstr(sift_index_ident(rel));
		else if (a->n[0] == 6)
			a->p[1] = (void *) quote_qualified_identifier(get_namespace_name(RelationGetNamespace(rel)), RelationGetRelationName(rel));
	}
}

static void
f1_pg_col_op(uint32 op, SiftF1PgArgs *a)
{
	if (op == 16)
	{
		if (a->n[0] == 0)
			SIFT_TEST_GATE(sift_test_shrink_gate, 3);
		else if (a->n[0] == 1)
			SIFT_TEST_GATE(a->b[0] && sift_test_release_gate, 6);
#ifdef SIFT_TESTING
		else if (a->n[0] == 2)
			sift_test_phase_wait(a->n[1] == 0 ? SIFT_TEST_PHASE_TOMB : SIFT_TEST_PHASE_TOMB_SWAPPED);
		else if (a->n[0] == 3)
			elog(LOG, "sift tomb rewrite: exclusive hold %lld us, %u entries appended meanwhile, %llu kept", (long long) a->i[0], a->n[1], (unsigned long long) a->u[0]);
		else if (a->n[0] == 4)
			SIFT_DIR_TEST_ENTER();
		else if (a->n[0] == 5)
			SIFT_DIR_TEST_POINT(a->b[0]);
		else if (a->n[0] == 6)
			SIFT_DIR_TEST_CHAIN_POINT();
		else if (a->n[0] == 7)
			SIFT_DIR_TEST_LEAVE(a->b[0]);
#endif
	}
	else if (op == 17)
	{
		if (a->n[0] == 0)
			a->b[0] = bms_is_empty((Bitmapset *) a->p[0]);
		else if (a->n[0] == 1)
		{
			a->p[2] = bms_del_members((Bitmapset *) a->p[0], (const Bitmapset *) a->p[1]);
			a->i[0] = bms_num_members((const Bitmapset *) a->p[2]);
		}
		else if (a->n[0] == 2)
		{
			a->p[2] = RegisterSnapshot(GetTransactionSnapshot());
			a->p[3] = sift_mem_allocset_create(CurrentMemoryContext, (const char *) a->p[0]);
		}
		else if (a->n[0] == 3)
			a->b[0] = sift_check_step((SiftCheck *) a->p[0], a->u[0], (SiftCheckStep) a->p[1], a->p[2]);
		else if (a->n[0] == 4)
			((void (*) (void *)) a->p[0]) (a->p[1]);
		else if (a->n[0] == 5)
			a->b[0] = ((bool (*) (SiftCheck *, void *)) a->p[0]) ((SiftCheck *) a->p[1], a->p[2]);
		else if (a->n[0] == 6)
			sift_errctx_segment((SiftErrCtx *) a->p[0], a->u[0]);
		else if (a->n[0] == 7)
			sift_errctx_whole((SiftErrCtx *) a->p[0]);
		else if (a->n[0] == 8)
			SIFT_TEST_GATE(sift_test_check_gate, (int) a->i[0]);
		else if (a->n[0] == 9)
			sift_mem_assert_within((SiftMemTracker *) a->p[0]);
	}
	else if (op == 18)
	{
		if (a->n[0] == 0)
		{
			HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->n[1]));

			a->b[0] = tp != NULL;
			if (tp != NULL)
			{
				a->i[0] = ((Form_pg_class) GETSTRUCT(tp))->relpages;
				memcpy(&a->i[1], &((Form_pg_class) GETSTRUCT(tp))->reltuples, sizeof(float4));
				ReleaseSysCache(tp);
			}
		}
		else if (a->n[0] == 1)
			a->p[2] = AllocSetContextCreateInternal((MemoryContext) a->p[0], (const char *) a->p[1], ALLOCSET_SMALL_SIZES);
		else if (a->n[0] == 2)
			sift_cseg_decode_unit_leaves((SiftColSegment *) a->p[0], a->n[1], (const bool *) a->p[1], (SiftColBatch *) a->p[2]);
		else if (a->n[0] == 3)
			sift_cseg_zone((SiftColSegment *) a->p[0], (int) a->i[0], a->n[1], (SiftCZone *) a->p[1]);
		else if (a->n[0] == 4)
			a->p[2] = sift_cseg_open((Relation) a->p[0], (const SiftSegEntry *) a->p[1], (MemoryContext) a->p[3]);
		else if (a->n[0] == 5)
			sift_cwbuf_summary((Relation) a->p[0], (const SiftSegEntry *) a->p[1], &a->u[0], &a->u[1]);
		else if (a->n[0] == 6)
		{
			if (a->b[0])
				sift_bm25_stats_snap((Relation) a->p[0], (const SiftDirSnapshot *) a->p[1], (SiftIndexStats *) a->p[2]);
			else if (a->b[1])
				sift_bm25_stats((Relation) a->p[0], (SiftIndexStats *) a->p[2]);
			else
				sift_col_stats((Relation) a->p[0], (SiftIndexStats *) a->p[2]);
		}
		else if (a->n[0] == 7)
			sift_tbl_refresh((Relation) a->p[0], (SiftTblRel *) a->p[1]);
		else if (a->n[0] == 8)
			sift_tbl_refresh_full((Relation) a->p[0], (SiftTblRel *) a->p[1]);
		else if (a->n[0] == 9)
			a->n[2] = sift_tbl_wbuf_page((Relation) a->p[0], (SiftTblSeg *) a->p[1], a->n[2]);
		else if (a->n[0] == 10)
			a->p[1] = (void *) sift_tbl_chains((Relation) a->p[0]);
		else if (a->n[0] == 11)
			sift_tbl_maintain((Relation) a->p[0], a->b[0], a->b[1], (SiftTblMaintain *) a->p[1]);
		else if (a->n[0] == 12)
			a->p[1] = index_open(a->b[0] ? sift_rel_must_exist((Oid) a->n[2]) : (Oid) a->n[2], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 13)
			index_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 14)
			sift_col_reads_flush((Relation) a->p[0]);
		else if (a->n[0] == 15)
			a->b[0] = sift_col_promote_tick((Relation) a->p[0]);
		else if (a->n[0] == 16)
			a->b[0] = sift_col_fold_tick((Relation) a->p[0]);
		else if (a->n[0] == 17)
		{
			const SiftColIndexMeta *meta = sift_col_index_defs((Relation) a->p[0]);

			a->i[1] = -1;
			for (int i = 0; i < meta->ncols; i++)
				if (meta->cols[i].attno == (int) a->i[0] + 1 && meta->cols[i].parent < 0)
				{
					a->i[1] = i;
					break;
				}
		}
		else if (a->n[0] == 18)
		{
			a->p[1] = (void *) sift_f1_idx_layout((Relation) a->p[0]);
			sift_f1_idx_stats((Relation) a->p[0], (SiftSrcStats *) a->p[2]);
			a->p[3] = (void *) sift_col_zones((Relation) a->p[0], false);
		}
		else if (a->n[0] == 19)
			a->p[1] = (void *) sift_col_rel((Relation) a->p[0]);
		else if (a->n[0] == 20)
			a->p[1] = table_open((Oid) a->n[1], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 21)
			table_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 22)
			a->n[1] = sift_meta_resolve_major((Relation) a->p[0]);
	}
	else if (op == 19)
	{
		if (a->n[0] == 0)
			a->u[0] = (uint64) CStringGetTextDatum((const char *) a->p[0]);
		else if (a->n[0] == 1)
			part_row_emit((PartRow *) a->p[0]);
		else if (a->n[0] == 2)
			put_percent((StatusRow *) a->p[0], (int) a->i[0], a->i[1], a->i[2]);
		else if (a->n[0] == 3)
			a->p[2] = sift_mops_open_maintain((const SiftMaintOps *) a->p[0], (Oid) a->n[2]);
		else if (a->n[0] == 4)
			a->b[0] = sift_maint_lock((Relation) a->p[1], a->b[0]);
		else if (a->n[0] == 5)
			a->b[0] = ((const SiftMaintOps *) a->p[0])->rewrite_due && ((const SiftMaintOps *) a->p[0])->rewrite_due((Relation) a->p[1]);
		else if (a->n[0] == 6)
		{
			uint64		busy = 0;

			a->b[0] = ((const SiftMaintOps *) a->p[0])->merge_next((Relation) a->p[1], false, SIFT_GOAL_BACKGROUND, true, &busy) == SIFT_STEP_DONE;
		}
		else if (a->n[0] == 7)
			sift_mops_reclaim_space((const SiftMaintOps *) a->p[0], (Relation) a->p[1], DEBUG1);
		else if (a->n[0] == 8)
			sift_worker_ok((Relation) a->p[1], (SiftJob) a->n[2], a->i[0]);
		else if (a->n[0] == 9)
			sift_inspect_maintain_table_acl((Relation) a->p[1]);
		else if (a->n[0] == 10)
			a->p[2] = sift_mem_allocset_create((MemoryContext) a->p[0], (const char *) a->p[1]);
		else if (a->n[0] == 11)
		{
			const SiftColUnit *u = (const SiftColUnit *) a->p[0];
			ColUnit    *cu = u->priv;

			if (!a->b[2])
			{
				a->b[0] = cu->lane || f1_unit_clean(cu) || !unit_pages_allvisible(cu);
				a->b[1] = cu->live != NULL;
				a->n[2] = cu->net_dead;
				a->n[3] = u->nrows;
			}
			else
			{
				uint32		ndead;

				/* check-memory: allow bounded to one F1 unit */
				cu->live = MemoryContextAllocZero(cu->src->arena, SIFT_COL_NWORDS(u->nrows) * sizeof(uint64));
				ndead = sift_cseg_live_dead(cu->seg, cu->u, cu->live);
				if (sift_cseg_net_has(cu->seg, cu->u, ndead))
					cu->net_dead = ndead;
				a->n[2] = cu->net_dead;
			}
		}
		else if (a->n[0] == 12)
			a->p[2] = sift_cseg_net_due((SiftColSegment *) a->p[0]) ? sift_cseg_net_build((SiftColSegment *) a->p[0]) : NULL;
		else if (a->n[0] == 13)
		{
			int			nx = 0;

			a->u[0] = sift_col_net_write((SiftWriteTarget *) a->p[1], (SiftColSegment *) a->p[0], (const SiftSegEntry *) a->p[2], (StringInfo) a->p[3], &nx);
		}
		else if (a->n[0] == 14)
			((SiftF1Src *) a->p[0])->rd->vet(((SiftF1Src *) a->p[0])->src, &((SiftF1Src *) a->p[0])->unit, (uint64 *) a->p[1]);
		else if (a->n[0] == 15)
			a->p[2] = (void *) sift_tomb_hot_roots(((SiftF1Src *) a->p[0])->hot, (const uint64 *) a->p[1], (int) a->i[0], (uint64 *) a->p[3]);
		else if (a->n[0] == 16)
		{
			SiftF1Src  *s = (SiftF1Src *) a->p[0];

			a->b[0] = s->bridge == NULL || s->rd->unit_bridge == NULL || s->rd->unit_bridge(s->src, &s->unit, s->bridge);
		}
		else if (a->n[0] == 17)
			sift_col_pagg_spec((Relation) a->p[0], (SiftCPaggSpec *) a->p[1]);
		else if (a->n[0] == 18)
		{
			const SiftMaintOps *ops = (const SiftMaintOps *) a->p[0];

			if (ops != NULL && a->n[1] == 0 && ops->relocated != NULL)
				ops->relocated((Relation) a->p[1], a->u[0], a->u[1], a->u[2]);
			else if (ops != NULL && a->n[1] == 1 && ops->switched != NULL)
				ops->switched((Relation) a->p[1]);
		}
		else if (a->n[0] == 19)
			a->b[0] = sift_relid_is_sift_table((Oid) a->n[1]);
	}
}

SiftStatus
sift_f1_pg_op(uint32 op, SiftF1PgArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (op < 10)
			f1_pg_buf_op(op, a);
		else if (op < 16)
			f1_pg_tomb_cb_op(op, a);
		else
			f1_pg_col_op(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}

