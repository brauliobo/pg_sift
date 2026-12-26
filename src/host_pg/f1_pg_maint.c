/*
 * src/host_pg/f1_pg_maint.c - Flat SIFT_HOST_TRY PG C-API leaf dispatcher,
 * maint_col_ops vtable, and trigger/SQL trampolines for Format 1 maint, fold, and track.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "partitioning/partdesc.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/lock.h"
#include "storage/procarray.h"
#include "utils/partcache.h"
#include "utils/timestamp.h"
#include "agg/stats.h"
#include "bm25/merge/merge.h"
#include "col/am/track.h"
#include "col/f1/maint/int.h"
#include "col/f1/order/bound.h"
#include "col/keystore/keystore.h"
#include "col/track_hear.h"
#include "core/bounds.h"
#include "core/catmemo.h"
#include "core/f1/dirpart.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/options.h"
#include "core/maint/vacuum.h"
#include "core/shm/dsmreg.h"
#include "core/subxact.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#ifdef SIFT_TESTING
bool		sift_test_no_track = false, sift_test_no_chain_root = false;
int			sift_test_col_track_gate = 0, sift_test_col_track_decided_gate = 0;
#endif
#define ORPHAN_LOCK_TIMEOUT_MS	"20"
#define ORPHAN_SHM_NAME			"sift_col_orphans_1"
#define ORPHAN_SHM_SLOTS		64
#define ORPHAN_PENDING_XIDS		8
typedef struct OrphanDbSlot {
	Oid			db;
	uint32		state;
	int32		worker_pid, procno;
	TimestampTz claim_ts;
	uint64		seq;
	TimestampTz fired_at;
	TransactionId xids[ORPHAN_PENDING_XIDS];
	int			nxids;
} OrphanDbSlot;
typedef struct OrphanShm {
	slock_t		lock;
	OrphanDbSlot slots[ORPHAN_SHM_SLOTS];
} OrphanShm;
typedef struct TrackTriggerC {
	Oid			oid, relid;
} TrackTriggerC;
typedef struct TrackTriggerEventC {
	bool		called_as_trigger, fired_after, fired_for_row, fired_by_insert, fired_by_update, has_oldtable, hot_new, trig_is_heap_only;
	Oid			tg_oid, tg_relid;
	uint32		trig_blk;
	uint16		trig_off, _pad0;
	void	   *tg_relation, *tg_trigtuple, *tg_oldtable;
	const void *tg_updatedcols;
} TrackTriggerEventC;
typedef struct DvRouteArg {
	int			cut_leaf;
	bool		has_val, has_null;
	int64		lo, hi;
} DvRouteArg;
typedef struct R3RootsCtx {
	Relation	index, heap;
	bool		found;
} R3RootsCtx;
typedef struct R3HeapDead {
	IndexFetchTableData *scan;
	TupleTableSlot *slot;
	BlockNumber nblocks;
	SiftDirSnapshot *snap;
	int		   *ord;
	MemoryContext scx;
} R3HeapDead;
extern uint32_t sift_r3_f1_made_ring_slot(void);
extern SiftStatus sift_rs_col_f1_track_old_rows(const TrackTriggerEventC *ev, SiftErrBuf *eb);
extern void sift_rs_b2_cb_void(uint32 id, void *a, void *b, void *c, uint64 u0, uint64 u1);
extern uint64 sift_rs_b2_cb_u64(uint32 id, void *a, const void *b, int64 i0, uint64 u0, void *c);
extern void sift_rs_b2_ext_cb(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p);
extern void sift_rs_b2_tally_cb(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p);
extern bool sift_rs_b2_fold_dead_cb(ItemPointer tid, void *arg);
extern SiftStatus sift_rs_col_stamps_sql(FunctionCallInfo fcinfo, SiftErrBuf *eb);
extern void sift_rs_b2_mops_bd_wbuf(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *st, IndexBulkDeleteResult *res);
extern void sift_rs_b2_mops_bd_imm(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *st, IndexBulkDeleteResult *res);
extern SiftStepResult sift_rs_b2_mops_promote_next(Relation i, bool p, uint64 *b);
extern SiftStepResult sift_rs_b2_mops_merge_next(Relation i, bool f, SiftMergeGoal g, bool p, uint64 *b);
extern void sift_rs_b2_mops_net(Relation i);
extern void sift_rs_b2_mops_roots(Relation i, Relation h);
extern void sift_rs_b2_mops_reap(Relation i, Relation h);
extern void sift_rs_b2_mops_switching(Relation i, const uint64 *old, int nold);
extern void sift_rs_b2_mops_relocated(Relation i, uint64 g1, uint64 g2, uint64 recut);
extern const char *sift_rs_b2_mops_rewrite_due(Relation i);
extern bool sift_rs_b2_mops_rewrite_all(const char *why);
extern void sift_rs_b2_mops_vac_done(Relation i);
static SiftCatMemo track_memo_ring;
static SiftChainRoots r3_rowmemo_hot;
static OrphanShm *orphan_shm_ptr;
static bool orphan_shm_unavail, r3_orphan_worker_owns_slot;
static int	r3_my_slot_idx = -1;
static LOCKTAG r3_worker_tag;
static MemoryContext r3_worker_cx;
static void orphan_shm_init(SIFT_DSM_INIT_ARGS) {
	memset(ptr, 0, sizeof(OrphanShm));
	SpinLockInit(&((OrphanShm *) ptr)->lock);
}
static OrphanShm *orphan_shm_get(void) {
	if (orphan_shm_ptr == NULL && !orphan_shm_unavail) {
		orphan_shm_ptr = sift_dsm_try(ORPHAN_SHM_NAME, sizeof(OrphanShm), orphan_shm_init);
		orphan_shm_unavail = orphan_shm_ptr == NULL;
	}
	return orphan_shm_ptr;
}
static void r3_orphan_worker_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	OrphanShm  *shm = orphan_shm_get();
	if (shm == NULL || !r3_orphan_worker_owns_slot || r3_my_slot_idx < 0)
		return;
	SpinLockAcquire(&shm->lock);
	if (shm->slots[r3_my_slot_idx].db == MyDatabaseId && shm->slots[r3_my_slot_idx].worker_pid == MyProcPid)
		shm->slots[r3_my_slot_idx].worker_pid = shm->slots[r3_my_slot_idx].procno = shm->slots[r3_my_slot_idx].state = 0;
	SpinLockRelease(&shm->lock);
	r3_orphan_worker_owns_slot = false;
	r3_my_slot_idx = -1;
}
static void r3_gone_xact_cb(XactEvent ev, void *a pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_col_track_gone_xact((int) ev, &_sift_eb)); }
static void r3_rowmemo_reset(XactEvent ev, void *a pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE)
		r3_rowmemo_hot.roots_read = false;
}
static void r3_rowmemo_inval(Datum a pg_attribute_unused(), int cid, uint32 h) { sift_rs_col_rows_memo_inval(cid == INDEXRELID, h); }
static bool r3_maint_vac_trunc(Relation i) { return sift_col_options(i)->vacuum_truncate; }
static void r3_maint_dv_switched(Relation i) { UnlockPage(i, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock); }
static SiftStepResult r3_worker_step_cb(Oid idx, TimestampTz s pg_attribute_unused(), bool l) { CF_RET(NULL, int, SIFT_STEP_IDLE, sift_rs_maint_worker_step(idx, l, &_cf_o, &_sift_eb)); }
static void r3_dir_mut_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) { sift_rs_b2_cb_void(0, m, d, a, 0, 0); }
static void r3_net_write_cb(Relation idx, SiftWriteTarget *wt, const void *arg) { sift_rs_b2_cb_void(1, idx, wt, (void *) arg, 0, 0); }
static bool r3_mrg_mostly_dead(Relation idx, const SiftSegEntry *e) { return sift_rs_b2_cb_u64(0, idx, e, 0, 0, NULL) != 0; }
static bool r3_reads_wbuf_due(Relation idx) { return sift_rs_b2_cb_u64(1, idx, NULL, 0, 0, NULL) != 0; }
static bool r3_reads_fold_due(Relation idx) { return sift_rs_b2_cb_u64(2, idx, NULL, 0, 0, NULL) != 0; }
static bool dv_noted_keys(int leaf, const void *arg, int64 *lo, int64 *hi, bool *null) {
	const DvRouteArg *d = arg;
	if (leaf != d->cut_leaf || !(d->has_val || d->has_null))
		return false;
	*null = !d->has_val;
	*lo = d->has_val ? d->lo : PG_INT64_MIN;
	*hi = d->has_val && !d->has_null ? d->hi : PG_INT64_MAX;
	return true;
}
static bool r3_heap_dead(const ItemPointerData *tid, void *arg) {
	R3HeapDead *h = arg;
	ItemPointerData t = *tid;
	bool		ag = false, ad = false;
	return (ItemPointerGetBlockNumber(tid) >= h->nblocks) ? true : (table_index_fetch_tuple(h->scan, &t, SnapshotAny, h->slot, &ag, &ad), ad);
}
static void r3_str_root_cb(void *arg) {
	R3RootsCtx *c = arg;
	TupleDesc	desc = RelationGetDescr(c->index);
	IndexInfo  *info = BuildIndexInfo(c->index);
	EState	   *es = CreateExecutorState();
	TupleTableSlot *sl = table_slot_create(c->heap, NULL);
	TableScanDesc sc = sift_table_beginscan(c->heap, SnapshotAny, 0, NULL);
	SiftMemTracker mt;
	bool		found = false;
	uint64		n = 0;
	sift_mem_init_sub(&mt, "col_roots_verify", CurrentMemoryContext, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	GetPerTupleExprContext(es)->ecxt_scantuple = sl;
	while (!found && table_scan_getnextslot(sc, ForwardScanDirection, sl)) {
		Datum		vals[INDEX_MAX_KEYS];
		bool		nulls[INDEX_MAX_KEYS];
		if ((++n & 255) == 0)
			sift_mem_assert_within(&mt);
		if ((n & 1023) == 0)
			sift_vacuum_delay_point();
		FormIndexDatum(info, sl, es, vals, nulls);
		for (int i = 0; !found && i < info->ii_NumIndexAttrs; i++)
			if (TupleDescAttr(desc, i)->atttypid == JSONBOID && !nulls[i]) {
				MemoryContext old = MemoryContextSwitchTo(GetPerTupleMemoryContext(es));
				JsonbValue	v;
				found = JsonbExtractScalar(&DatumGetJsonbP(vals[i])->root, &v) && v.type == jbvString;
				MemoryContextSwitchTo(old);
			}
		ResetPerTupleExprContext(es);
	}
	table_endscan(sc), ExecDropSingleTupleTableSlot(sl), FreeExecutorState(es), c->found = found;
}
static bool r3_drop_worker_drop_one_inner(Oid trig_oid, Oid relid, Oid funcoid) {
	volatile bool done = true;
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	SIFT_PG_TRY_QUIET();
	{
		SetConfigOption("lock_timeout", ORPHAN_LOCK_TIMEOUT_MS, PGC_SUSET, PGC_S_SESSION);
		LockRelationOid(relid, AccessExclusiveLock);
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		PushActiveSnapshot(GetTransactionSnapshot());
		if (sift_rs_b2_cb_u64(3, NULL, NULL, (int64) trig_oid, (uint64) funcoid, NULL) != 0)
			sift_col_track_delete_trigger(trig_oid);
		PopActiveSnapshot();
		CommitTransactionCommand();
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *ed;
		MemoryContextSwitchTo(r3_worker_cx);
		ed = CopyErrorData();
		if (ed->sqlerrcode != ERRCODE_LOCK_NOT_AVAILABLE)
			PG_RE_THROW();
		FlushErrorState();
		FreeErrorData(ed);
		AbortCurrentTransaction();
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		done = false;
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(r3_worker_cx);
	return done;
}
static bool r3_update_may_move_rows(Relation rel, const Bitmapset *updated) {
	PartitionKey key;
	PartitionDesc desc;
	if (rel->rd_rel->relkind != RELKIND_PARTITIONED_TABLE)
		return false;
	key = RelationGetPartitionKey(rel);
	for (int i = 0; i < key->partnatts; i++)
		if (get_partition_col_attnum(key, i) == 0 || bms_is_member(get_partition_col_attnum(key, i) - FirstLowInvalidHeapAttributeNumber, updated))
			return true;
	desc = RelationGetPartitionDesc(rel, true);
	for (int i = 0; i < desc->nparts; i++)
		if (!desc->is_leaf[i])
			return true;
	return false;
}
const SiftMaintOps maint_col_ops = {
	.name = "sift_col", .worker = SIFT_WK_COL_MAINT, .step_lock = ExclusiveLock, .vacuum_to_fixed_point = true, .vacuum_budget = true, .force_seals = true,
	.vacuum_truncate = r3_maint_vac_trunc, .vacuum_seal = sift_cwbuf_seal_vacuum, .vacuum_rotate = sift_cwbuf_rotate, .is_index = sift_col_is_index,
	.seal = sift_cwbuf_seal, .promote_next = sift_rs_b2_mops_promote_next, .merge_next = sift_rs_b2_mops_merge_next, .bulkdelete_immutable = sift_rs_b2_mops_bd_imm,
	.bulkdelete_wbuf = sift_rs_b2_mops_bd_wbuf, .bulkdelete_tomb = maint_bulkdelete_tomb, .vacuum_net = sift_rs_b2_mops_net, .vacuum_heap = sift_rs_b2_mops_roots,
	.vacuum_log = maint_vacuum_log, .vacuum_skipped = sift_rs_b2_mops_reap, .switching = sift_rs_b2_mops_switching, .switched = r3_maint_dv_switched,
	.relocated = sift_rs_b2_mops_relocated, .rewrite_due = sift_rs_b2_mops_rewrite_due, .rewrite_all = sift_rs_b2_mops_rewrite_all, .vacuum_done = sift_rs_b2_mops_vac_done,
};
static uint64 f1b2_dispatch(uint32 op, CpgCall *c) {
	switch (op) {
	case 1: {
		SiftSegEntry *e = NULL;
		SiftDirPart *p = NULL;
		int			n = sift_dir_parts_read(c->p[0], c->p[1], &e, &p);
		return (c->p[0] = e, c->p[1] = p, (uint64) n);
	}
	case 2: return (sift_dir_part_replace(c->p[0], (int) c->i[1], c->p[1], (int) c->i[2], c->p[2]), 0);
	case 5: return (uint64) (uintptr_t) sift_dir_alloc((int) c->i[1]);
	case 6: return (sift_dir_update(c->p[0], &(SiftDirChange){.fn = c->p[1] ? r3_dir_mut_cb : NULL, .arg = c->p[1], .release = c->p[2], .nrelease = (int) c->i[1], .nadd = (int) c->i[2], .immediate = c->b[0], .extra = InvalidBuffer}), 0);
	case 10: return (uint64) (uintptr_t) (c->b[0] ? sift_col_log_header(c->p[0]) : sift_col_log(c->p[0]));
	case 11: return (sift_col_log_create(c->p[0]), 0);
	case 12: return (sift_tomb_sync_all(c->p[0], c->p[1]), 0);
	case 13: return (sift_tomb_walk_begin(c->p[0], c->p[1]), 0);
	case 14: return (uint64) (uintptr_t) sift_tomb_walk_next(c->p[0]);
	case 15: {
		uint32		n = 0;
		void	   *e = sift_tomb_walk_next_rec(c->p[0], c->p[1], &n);
		return (c->u[1] = n, (uint64) (uintptr_t) e);
	}
	case 16: return (sift_tomb_walk_end(c->p[0]), 0);
	case 17: return (sift_tomb_each_begin(c->p[0], c->p[1], CurrentMemoryContext), 0);
	case 18: {
		uint32		n = 0;
		const void *a = sift_tomb_each_next(c->p[0], &n);
		return (c->u[1] = n, (uint64) (uintptr_t) a);
	}
	case 19: return (sift_tomb_each_end(c->p[0]), 0);
	case 20: return (sift_tomb_append_many(c->p[0], c->p[1], c->p[2], (int) c->i[1]), 0);
	case 21: return sift_tomb_find_seg(c->p[1]) != NULL ? sift_tomb_entries(c->p[0], c->p[1]) : 0;
	case 22:
		sift_tomb_set_format(c->p[0], (uint8) c->u[0]);
		return (CacheInvalidateRelcache(c->p[0]), 0);
	case 23: return sift_col_marks_paid(c->p[0], c->p[1], c->u[0]);
	case 24: return (maint_bulkdelete_tomb(c->p[0], c->p[1], c->p[2] ? sift_rs_b2_fold_dead_cb : NULL, c->p[2], c->p[3]), 0);
	case 25: return ConditionalLockRelationOid((Oid) c->u[0], (LOCKMODE) c->i[1]);
	case 26: return (LockRelationOid((Oid) c->u[0], (LOCKMODE) c->i[1]), 0);
	case 27:
		SET_LOCKTAG_ADVISORY(r3_worker_tag, MyDatabaseId, 0x51F8, 1, 2);
		return LockAcquire(&r3_worker_tag, ExclusiveLock, true, c->b[0]) != LOCKACQUIRE_NOT_AVAIL;
	case 28: return LockRelease(&r3_worker_tag, ExclusiveLock, true);
	case 29: return (uint64) sift_wal_snapshot_conflict(c->p[0], InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId) c->u[0]));
	case 30: return GetOldestNonRemovableTransactionId(NULL);
	case 31: return GetTopTransactionId();
	case 32: return sift_col_stmt_cid();
	case 35: return (sift_maint_promote_n(c->p[0], c->u[0], (uint32) c->u[1], c->p[1], (int) c->i[1], c->p[2], (int) c->i[2], "promoted a sealed column segment of", (TimestampTz) c->i[3], c->u[2]), 0);
	case 36: {
		SiftMaintInputs mi = sift_maint_inputs(c->p[0], c->p[1], (int) c->i[1]);
		return (sift_maint_replace_partitions(c->p[0], mi.gens, (int) c->i[1], c->p[2], (int) c->i[2], mi.release, mi.nrelease, psprintf("merged %d column segments into %d of", (int) c->i[1], (int) c->i[2]), (TimestampTz) c->i[3], (int64) c->u[0], (int) c->i[4], (int) c->i[5], c->p[3]), 0);
	}
	case 37: {
		SiftMaintInputs mi = sift_maint_inputs(c->p[0], c->p[1], (int) c->i[1]);
		return (c->p[0] = mi.gens, c->p[1] = mi.release, c->i[0] = mi.nrelease, mi.bytes);
	}
	case 38: return sift_maint_request_worker(c->p[0], (SiftWorkerKind) c->i[1]);
	case 39: return sift_maint_register_worker(c->p[0], (SiftWorkerKind) c->i[1]);
	case 40: return sift_maint_worker_connect((Datum) c->u[0], c->p[0]);
	case 41: return sift_maint_stay_begin((Oid) c->u[0], (SiftWorkerKind) c->i[1]);
	case 42: return (sift_maint_worker_stay((Oid) c->u[0], (TimestampTz) c->i[1], r3_worker_step_cb), 0);
	case 43: return (uint64) sift_maint_orphan_sweep(c->p[0]);
	case 44: return (sift_col_options(c->p[0])->vacuum_truncate) ? (sift_maint_space_rounds(c->p[0], NULL, DEBUG1, (uint64) RelationGetNumberOfBlocks((Relation) c->p[0]) * BLCKSZ), 0) : 0;
	case 45: case 46: case 47: case 48: return op == 45 ? sift_maint_shrink_target(c->p[0], &c->i[1]) : op == 46 ? sift_maintenance_busy(c->p[0]) : op == 47 ? (uint64) sift_recycle(c->p[0]) : (sift_worker_ok(c->p[0], (SiftJob) c->i[1], (TimestampTz) c->i[2]), 0);
	case 49: {
		SiftMaintReq req = {.db = MyDatabaseId, .rel = RelationGetRelid((Relation) c->p[0]), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT};
		SiftMaintEnq enq = sift_maint_enqueue_here(&req);
		if (enq != SIFT_ENQ_UNAVAILABLE) {
			if (enq != SIFT_ENQ_COALESCED)
				sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		} else if (sift_maint_register_worker(c->p[0], SIFT_WK_COL_TRACK))
			sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		return 0;
	}
	case 50: return (uint64) (uintptr_t) sift_mops_open(&maint_col_ops, (Oid) c->u[0], (LOCKMODE) c->i[1]);
	case 51: return (uint64) (uintptr_t) sift_mops_open_maintain(&maint_col_ops, (Oid) c->u[0]);
	case 52: return (sift_mops_after_seal(&maint_col_ops, c->p[0], true), 0);
	case 53: return (sift_rs_f1_set_made_ring_fn(sift_r3_f1_made_ring_slot), sift_mops_register(&maint_col_ops), 0);
	case 54: return (uint64) (uintptr_t) sift_mops_bulkdelete(&maint_col_ops, c->p[0], c->p[1], (IndexBulkDeleteCallback) c->p[2], c->p[3]);
	case 55: return (uint64) (uintptr_t) sift_mops_vacuumcleanup(&maint_col_ops, c->p[0], c->p[1]);
	case 56: return (uint64) sift_mops_promote(&maint_col_ops, c->p[0], false, INT_MAX);
	case 57: return sift_mops_merge_step(&maint_col_ops, c->p[0], false);
	case 58: return (sift_mops_cut_free_end(&maint_col_ops, c->p[0]), 0);
	case 59: return (uint64) (sift_mops_rewrite(&maint_col_ops, c->p[0]) >= 0);
	case 62: {
		volatile bool merged = false;
		int			w = (int) c->i[1];
#ifdef SIFT_TESTING
		if (sift_test_col_merge_workers >= 0)
			w = Min(w, sift_test_col_merge_workers);
#endif
		maint_merge_workers = w;
		maint_after_build = true;
		PG_TRY();
		{
			merged = sift_mops_rewrite(&maint_col_ops, c->p[0]) > 0;
		}
		PG_FINALLY();
		{
			maint_merge_workers = 0;
			maint_after_build = false;
		}
		PG_END_TRY();
		return merged;
	}
	case 63:
		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
		return 0;
	case 64: return (CommitTransactionCommand(), 0);
	case 65: return (CommandCounterIncrement(), 0);
	case 66:
		if (c->b[0] && ActiveSnapshotSet())
			return 0;
		PushActiveSnapshot(GetTransactionSnapshot());
		return 1;
	case 67: return (PopActiveSnapshot(), 0);
	case 68:
		PreventCommandIfReadOnly(c->p[0]);
		PreventCommandDuringRecovery(c->p[0]);
		return 0;
	case 69: {
		volatile bool failed = false;
		Oid			idx = (Oid) c->u[0];
		MemoryContext cx = c->p[1];
		const char *volatile *nm = c->p[2];
		PG_TRY();
		{
			sift_rs_b2_cb_void(2, c->p[0], c->p[1], c->p[2], c->u[0], (uint64) c->i[1]);
		}
		PG_CATCH();
		{
			sift_maint_worker_failed("sift_col", idx, *nm, cx);
			failed = true;
		}
		PG_END_TRY();
		return failed;
	}
	case 70: case 71: case 72: case 73: case 74: return op == 70 ? (uint64) (uintptr_t) sift_try_open_index((Oid) c->u[0], (LOCKMODE) c->i[1]) : op == 71 ? (uint64) (uintptr_t) try_index_open((Oid) c->u[0], (LOCKMODE) c->i[1]) : op == 72 ? (uint64) (uintptr_t) try_relation_open((Oid) c->u[0], (LOCKMODE) c->i[1]) : op == 73 ? IndexGetRelation((Oid) c->u[0], c->b[0]) : (uint64) (uintptr_t) sift_col_open_heap_briefly(c->p[0], (LOCKMODE) c->i[1], c->p[1]);
	case 75: {
		SiftMaintSwitch swd = {.old = c->p[2], .nold = 1, .neu = c->p[3]};
		sift_wt_publish(c->p[0], &(SiftDirChange){.fn = sift_maint_switch_segments, .arg = &swd, .nadd = 1, .release = c->p[1], .nrelease = (int) c->i[1], .extra = InvalidBuffer});
		return 0;
	}
	case 76: case 77: case 78: case 79: return op == 76 ? (sift_wt_pace_worker(c->p[0]), 0) : op == 77 ? sift_colk_segment_bound(c->p[0], c->b[0], c->p[1]) : op == 78 ? sift_colk_aim_rows(c->p[0]) : sift_colk_heap_sbs(c->p[0]);
	case 81: case 82: case 83: case 84: case 85: case 86: return op == 81 ? (sift_scope_report(c->p[0], c->p[1], (int) c->i[1], c->u[0], c->u[1], c->u[2], c->u[3]), 0) : op == 82 ? (sift_scope_journals_validate(), 0) : op == 83 ? (uint64) (uintptr_t) sift_scope_stale_begin(c->p[0], c->p[1]) : op == 84 ? sift_scope_stale(c->p[0], c->p[1]) : op == 85 ? sift_scope_floor_stale(c->p[0]) : (sift_scope_stale_end(c->p[0]), 0);
	case 87: {
		SiftFreeStats fs = sift_store_free_stats(c->p[0]);
		return (c->i[1] = fs.blocks, c->i[2] = fs.reusable, c->i[3] = fs.records, c->i[4] = sift_col_index_defs(c->p[0])->ncols, (uint64) (uintptr_t) sift_simd_level_name(sift_cpu.active));
	}
	case 88: return (sift_store_extent_map(c->p[0], c->b[0] ? sift_rs_b2_tally_cb : sift_rs_b2_ext_cb, c->p[1]), 0);
	case 89: return (uint64) (uintptr_t) sift_shrink_block_name((SiftShrinkBlock) c->i[1]);
	case 90: return (c->p[2] = (void *) sift_col_leaf_path(RelationGetDescr((Relation) c->p[0]), c->p[1]), c->p[3] = (void *) sift_col_leaf_type(RelationGetDescr((Relation) c->p[0]), c->p[1]), 0);
	case 91: {
		const SiftColLeafStats *ls = sift_col_leaf_stats(c->p[0], false);
		bool		fl = false;
		for (int k = 0; k < sift_col_index_defs(c->p[0])->ncols; k++)
			fl |= ls[k].has_ovf;
		return fl;
	}
	case 92: {
		sift_inspect_expect((Oid) c->u[0], "sift_col", c->p[0]);
		Relation	idx = sift_mops_open(&maint_col_ops, (Oid) c->u[0], AccessShareLock);
		return (sift_check_inspect(RelationGetRelid(idx)), (uint64) (uintptr_t) idx);
	}
	case 93: return (uint64) (uintptr_t) sift_col_index_ref(c->p[0]);
	case 94: return (uint64) (uintptr_t) sift_col_final_name(c->p[0]);
	case 95: return (sift_require_writable(c->p[0]), 0);
	case 96: {
		Relation	heap = c->p[0];
		const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(RelationGetRelid(heap));
		if (tab != NULL) {
			const StdRdOptions *opt = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID ? (StdRdOptions *) heap->rd_options : NULL;
			int			base = opt && opt->autovacuum.vacuum_threshold >= 0 ? opt->autovacuum.vacuum_threshold : autovacuum_vac_thresh;
			double		sc = opt && opt->autovacuum.vacuum_scale_factor >= 0 ? opt->autovacuum.vacuum_scale_factor : autovacuum_vac_scale;
			c->i[1] = Max(tab->last_vacuum_time, tab->last_autovacuum_time), c->i[2] = (int64) Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0), c->i[3] = (int64) (base + sc * Max(tab->live_tuples, 0));
		}
		return tab != NULL;
	}
	case 97: return (uint64) PointerGetDatum(construct_array(c->p[0], (int) c->i[1], TEXTOID, -1, false, TYPALIGN_INT));
	case 98: return sift_merge_same_tier(c->p[0], c->p[1], (int) c->i[1]);
	case 99: {
		Relation	idx = c->p[0];
		SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(idx)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead};
		if (c->i[0] == 3) {
			SiftMergePolicy *hp = palloc(sizeof(SiftMergePolicy));
			*hp = pol;
			return (uint64) (uintptr_t) hp;
		}
		return (uint64) (c->i[0] == 1 ? sift_merge_pick(idx, &pol, c->p[1], c->b[0], c->p[2]) : sift_merge_pick_dead(idx, &pol, c->p[1], c->p[2]));
	}
	case 100: return sift_cschema_same_leaves(c->p[0], c->p[1], RelationGetDescr((Relation) c->p[2]));
	case 101: return sift_cwbuf_decoded(c->p[0], c->p[1], c->u[0]);
	case 102: return sift_scans_paid(c->p[0], c->p[1]);
	case 103: return (sift_scans_note(c->p[0], sift_col_source_meta(c->p[1])), 0);
	case 104: return (sift_reads_flush(c->p[0], r3_reads_wbuf_due, r3_reads_fold_due, NULL), 0);
	case 105: return sift_colp_merge(c->p[0], c->p[1], (int) c->i[1], (int) c->i[2], (int) c->i[3], GetCurrentTimestamp(), c->b[0]);
	case 106: return sift_cseg_dir_units(c->p[0]);
	case 107: return (uint64) (uintptr_t) sift_cseg_mirror_for(c->p[0], (int) c->i[1], (uint32 *) &c->u[1]);
	case 108: return (uint64) (uintptr_t) maint_segment_cx();
	case 109: return (uint64) (uintptr_t) MemoryContextStrdup(c->p[0], c->p[1]);
	case 110: {
		Buffer		buf = (Buffer) c->i[1];
		BlockNumber blk = (BlockNumber) c->u[0];
		OffsetNumber off = (OffsetNumber) c->u[1];
		bool		dead;
		if (!BufferIsValid(buf) || BufferGetBlockNumber(buf) != blk) {
			if (BufferIsValid(buf))
				ReleaseBuffer(buf);
			buf = ReadBuffer(c->p[0], blk);
		}
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		dead = off <= PageGetMaxOffsetNumber(BufferGetPage(buf)) && ItemIdIsDead(PageGetItemId(BufferGetPage(buf), off));
		LockBuffer(buf, BUFFER_LOCK_UNLOCK);
		return (c->i[1] = buf, dead);
	}
	case 111:
		if (BufferIsValid((Buffer) c->i[1]))
			ReleaseBuffer((Buffer) c->i[1]);
		return 0;
	case 112: {
		R3RootsCtx	ctx = {c->p[0], c->p[1], true};
		ErrorData  *e = sift_run_in_subxact(r3_str_root_cb, &ctx, NULL, NULL, 0);
		if (e != NULL) {
			ereport(LOG, (errmsg("sift_col index \"%s\": the string roots of its documents could not be looked for: %s", RelationGetRelationName((Relation) c->p[0]), e->message)));
			FreeErrorData(e);
			return 1;
		}
		return ctx.found;
	}
	case 113: return (c->p[1] = (void *) r3_heap_dead, (uint64) (uintptr_t) sift_table_index_fetch_begin(c->p[0]));
	case 114: return (table_index_fetch_end(c->p[0]), 0);
	case 115: return (uint64) run_step(c->p[0], false, r3_net_write_cb, c->p[1]);
	case 116:
#ifdef SIFT_TESTING
		if (c->i[1] == 0)
			SIFT_TEST_GATE(sift_test_repair_gate, (int) c->i[2]);
		else if (c->i[1] == 1 || c->i[1] == 8)
			sift_test_phase_wait(c->i[1] == 1 ? SIFT_TEST_PHASE_COL_FILL : SIFT_TEST_PHASE_COL_DELETE);
		else if (c->i[1] == 2)
			sift_col_test_inval(c->p[0]);
		else if (c->i[1] == 3 || (c->i[1] == 4 && sift_test_col_merge_panic && c->b[0]) || (c->i[1] == 5 && (sift_test_col_rollup_panic_armed || sift_test_col_merge_panic)))
			elog(PANIC, "sift test: the merge stops before the segments replace the old ones");
		else if (c->i[1] == 4 && sift_test_col_refresh_sleep_ms > 0) {
			pg_usleep(sift_test_col_refresh_sleep_ms * 1000L);
			CHECK_FOR_INTERRUPTS();
		} else if (c->i[1] == 5) {
			if (sift_test_col_merge_error)
				ereport(ERROR, (errcode(sift_test_col_merge_error == 2 ? ERRCODE_ADMIN_SHUTDOWN : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift test: the merge stops before the new segment replaces the old ones")));
			if (sift_test_col_refresh_sleep_armed > 0)
				pg_usleep(sift_test_col_refresh_sleep_armed * 1000L);
		} else if (c->i[1] == 6)
			SIFT_CLEAR_TEST_POINT();
		else if (c->i[1] == 7)
			sift_test_hold(c->i[2] == 0 ? sift_test_col_track_gate : sift_test_col_track_decided_gate);
		else if (c->i[1] == 9) {
			SIFT_TEST_GATE(sift_test_drop_gate, 9);
			SIFT_TEST_MUTANT(2, return 1);
		} else if (c->i[1] == 10)
			SIFT_TEST_GATE(sift_test_cleanup_gate, 11);
		else if (c->i[1] == 11)
			SIFT_TEST_MUTANT(3, return 1);
#endif
		return 0;
	case 117: {
		Relation	idx = c->p[0];
		const SiftColRel *r = c->b[0] ? sift_col_rel_private(idx, c->p[1]) : sift_col_rel(idx); /* check-memory: allow no lock or catalog read before last use */
		return (c->p[0] = (void *) r, c->p[1] = (void *) r->schema, c->p[2] = (void *) r->f1->policy, c->p[3] = (void *) &r->f1->pagg, c->p[4] = (void *) r->f1->cut, c->p[5] = (void *) r->scope_leaf, c->i[0] = r->f1->ncut, c->i[1] = r->nscope, c->i[2] = r->f1->nconn, c->b[0] = sift_col_key_cut(r), c->b[1] = r->track, (uint64) (uintptr_t) r->scope_cols);
	}
	case 118: {
		SiftColRel *r = sift_col_rel(c->p[0]); /* check-memory: allow no lock or catalog read before last use */
		int			cl = sift_col_int_cut_leaf(r);
		c->i[1] = cl;
		if (cl >= 0) {
			const SiftColDef *d = &r->schema->cols[cl];
			c->p[2] = (void *) d, c->b[0] = r->name[d->attno], c->i[2] = sift_col_index_attno_in(c->p[0], d->attno, c->p[1]);
		}
		return 0;
	}
	case 119: {
		Relation	idx = c->p[0];
		SiftColRel *r = sift_col_rel(idx); /* check-memory: allow no lock or catalog read before last use */
		return !r->rowkey || (sift_col_row_key_notnull(c->p[1], idx->rd_index->indkey.values[r->rowkey_attno - 1]) && OidIsValid(sift_col_row_key_unique(c->p[1], idx->rd_index->indkey.values[r->rowkey_attno - 1])));
	}
	case 125: return (uint64) sift_col_ric_origin(c->p[0]);
	case 126: return (uint64) (uintptr_t) quote_literal_cstr(sift_col_options_row_key(c->p[0]));
	case 127: return (list_free_deep(c->p[0]), 0);
	case 130: return ((Snapshot) c->p[0])->snapshot_type == SNAPSHOT_MVCC && (c->b[0] ? sift_col_track_made_before((Oid) c->u[0], c->p[0]) : !XidInMVCCSnapshot((TransactionId) c->u[2], c->p[0]));
	case 131: {
		TupleTableSlot *sl = c->p[0];
		bool		nl = false;
		Datum		key;
		SiftColValue v;
		slot_getsomeattrs(sl, Max((AttrNumber) c->i[1], (AttrNumber) c->i[2]));
		key = slot_getattr(sl, (AttrNumber) c->i[2], &nl);
		c->b[0] = nl;
		if (!nl)
			sift_col_datum_values(c->p[1], key, c->b[1], &v), c->i[0] = v.v.i;
		return 0;
	}
	case 132: {
		DvRouteArg	ra = {(int) c->i[1], c->b[0], c->b[1], c->i[2], c->i[3]};
		SiftKeyRange rng;
		return (uint64) (uintptr_t) (ra.cut_leaf >= 0 && sift_col_key_range_by(c->p[0], dv_noted_keys, &ra, &rng) ? sift_dir_read_range(c->p[0], &rng) : sift_dir_read(c->p[0]));
	}
	case 133: {
		MemoryContext old = MemoryContextSwitchTo(c->p[1]);
		void	   *res = sift_addr_idx_make(c->p[0], (uint32) c->u[0]);
		MemoryContextSwitchTo(old);
		return (uint64) (uintptr_t) res;
	}
	case 134: return (sift_xact_touch(), (c->u[1] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid) c->u[0])), c->u[2] = GetSysCacheHashValue1(INDEXRELID, ObjectIdGetDatum((Oid) c->u[0])), sift_col_track_index_live((Oid) c->u[0])));
	case 135: return sift_col_track_index_live((Oid) c->u[0]);
	case 136: {
		Relation	idx = c->p[0], tg = c->p[1];
		if (!c->b[0]) {
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) c->u[0], (OffsetNumber) c->u[1]);
			if (c->b[1]
#ifdef SIFT_TESTING
				&& !sift_test_no_chain_root
#endif
				)
				ItemPointerSetOffsetNumber(&tid, sift_chain_root(&r3_rowmemo_hot, tg, &tid));
			sift_col_tomb_hold_tid(idx, &tid);
		}
		return ((!c->b[0] || RelationGetIndexPredicate(idx) == NIL) && sift_conn_journal_on(idx)) ? (sift_conn_ended_row(idx, tg, c->p[2], c->b[0]), 0) : 0;
	}
	case 137: {
		Relation	idx = c->p[0], heap = c->p[1], oldr = c->p[2];
		const Bitmapset *upd = c->p[3];
		AttrNumber	oatt = sift_col_row_key_attno(idx, oldr);
		return c->b[0] && upd != NULL && !bms_is_member(oatt - FirstLowInvalidHeapAttributeNumber, upd) && (heap->trigdesc == NULL || !heap->trigdesc->trig_update_before_row) && RelationGetIndexPredicate(idx) == NIL && sift_col_updates_supersede() && !r3_update_may_move_rows(oldr, upd);
	}
	case 138: return (sift_col_track_old_keys(c->p[0], c->p[1], c->p[2], c->p[3], c->b[0]), 0);
	case 142: {
		Relation	heap = c->p[0];
		Buffer		vmbuf = (Buffer) c->i[1];
		BlockNumber blk = (BlockNumber) c->u[0];
		OffsetNumber *out = c->p[1];
		int			nout = 0;
		CHECK_FOR_INTERRUPTS();
		if (!VM_ALL_VISIBLE(heap, blk, &vmbuf)) {
			Buffer		buf = ReadBuffer(heap, blk);
			Page		page;
			SnapshotData dirty;
			InitDirtySnapshot(dirty);
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			page = BufferGetPage(buf);
			for (OffsetNumber off = FirstOffsetNumber, mx = PageGetMaxOffsetNumber(page); off <= mx; off++) {
				ItemId		lp = PageGetItemId(page, off);
				ItemPointerData tid;
				HeapTupleData tup;
				bool		ad;
				if (!ItemIdIsUsed(lp) || (ItemIdIsNormal(lp) && HeapTupleHeaderIsHeapOnly((HeapTupleHeader) PageGetItem(page, lp))))
					continue;
				ItemPointerSet(&tid, blk, off);
				if (ItemIdIsDead(lp) || !heap_hot_search_buffer(&tid, heap, buf, &dirty, &tup, &ad, true))
					out[nout++] = off;
			}
			UnlockReleaseBuffer(buf);
		}
		return (c->i[1] = vmbuf, (uint64) nout);
	}
	case 143: {
		List	   *l = c->b[0] ? RelationGetIndexList((Relation) c->p[0]) : find_all_inheritors((Oid) c->u[0], NoLock, NULL);
		Oid		   *out = c->p[1];
		int			n = 0;
		foreach_oid(oid, l)
			if (n < (int) c->i[1])
				out[n++] = oid;
		return (uint64) n;
	}
	case 144: return (sift_xact_touch(), sift_xact_callback(r3_rowmemo_reset, NULL), sift_syscache_register(RELOID, r3_rowmemo_inval, (Datum) 0), sift_syscache_register(INDEXRELID, r3_rowmemo_inval, (Datum) 0), 0);
	case 145: {
		ObjectAddress obj;
		ObjectAddressSet(obj, TriggerRelationId, (Oid) c->u[0]);
		return (sift_drop_object(&obj), 0);
	}
	case 146:
		sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count));
		sift_drop_stats.events++;
		if (!c->b[0])
			sift_keystore_note_drop((Oid) c->u[1]);
		else {
			sift_drop_stats.deferred++;
			sift_xact_keep_for_statement(r3_gone_xact_cb);
		}
		return 0;
	case 147: return SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) c->u[0]));
	case 148: return (sift_xact_touch(), sift_keystore_note_drop((Oid) c->u[0]), 0);
	case 149: return sift_keystore_finish_drops();
	case 150:
		sift_xact_callback(r3_gone_xact_cb, NULL);
		return (IsTransactionState()) ? (c->i[1] = (int64) GetCurrentStatementStartTimestamp(), sift_xact_keep_for_statement(r3_gone_xact_cb), 1) : (c->i[1] = 0, 0);
	case 151: return sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum((TransactionId) c->u[0]));
	case 152: return (sift_worker_nap((int) c->i[1]), 0);
	case 153: return (sift_shm_register_before_exit(r3_orphan_worker_exit, (Datum) 0), 0);
	case 154: return (sift_shm_wake((int) c->i[1]), 0);
	case 155: return (XactLockTableWait((TransactionId) c->u[0], NULL, NULL, XLTW_None), 0);
	case 156:
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
		return 0;
	case 157: return r3_drop_worker_drop_one_inner((Oid) c->u[0], (Oid) c->u[1], (Oid) c->u[2]);
	case 158: {
		Oid			funcoid = (Oid) c->u[0], hf = (Oid) c->u[1];
		Relation	trel;
		SysScanDesc sc = OidIsValid(hf) ? sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, hf, &trel) : (trel = table_open(TriggerRelationId, AccessShareLock), systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL));
		HeapTuple	tp;
		List	   *l = NIL;
		while (HeapTupleIsValid(tp = systable_getnext(sc))) {
			Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
			if (tg->tgfoid == funcoid && (!c->b[0] || !OidIsValid(sift_col_track_trigger_index(tg->oid)))) {
				TrackTriggerC *t = palloc(sizeof(TrackTriggerC));
				*t = (TrackTriggerC){tg->oid, tg->tgrelid};
				l = lappend(l, t);
			}
		}
		systable_endscan(sc), table_close(trel, AccessShareLock);
		{
			int			n = list_length(l), i = 0;
			TrackTriggerC *arr = n > 0 ? MemoryContextAlloc(c->p[0] ? (MemoryContext) c->p[0] : CurrentMemoryContext, (size_t) n * sizeof(TrackTriggerC)) : NULL;
			foreach_ptr(TrackTriggerC, t, l)
				arr[i++] = *t;
			return (c->p[1] = arr, (uint64) n);
		}
	}
	case 159: {
		ObjectAddress trig, idxa;
		sift_undepend(TriggerRelationId, (Oid) c->u[0], DEPENDENCY_AUTO, RelationRelationId, (Oid) c->u[1]);
		ObjectAddressSet(trig, TriggerRelationId, (Oid) c->u[0]);
		ObjectAddressSet(idxa, RelationRelationId, (Oid) c->u[1]);
		return (sift_depend(&idxa, &trig, DEPENDENCY_NORMAL), 0);
	}
	case 160: return superuser();
	case 161:
		if (c->i[0] == 0)
			ereport((int) c->i[2], (errcode((int) c->i[1]), errmsg("%s", (const char *) c->p[0]), c->p[1] ? errdetail("%s", (const char *) c->p[1]) : 0, c->p[2] ? errhint("%s", (const char *) c->p[2]) : 0));
		else
			SIFT_INVARIANT(false, "segment %llu left the directory while its partitions were recorded", (unsigned long long) c->u[0]);
		return 0;
	default: return 0;
	}
}
SiftStatus sift_f1b2_op(uint32 op, CpgCall *c, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		c->u[0] = f1b2_dispatch(op, c);
	}
	SIFT_HOST_CATCH();
	return st;
}
uint64 sift_f1b2_q(uint32 op, CpgCall *c) {
	switch (op) {
	case 1: case 2: case 3: case 4: case 5: return op == 1 ? RecoveryInProgress() : op == 2 ? ((Relation) c->p[0])->rd_rel->relam == HEAP_TABLE_AM_OID : op == 3 ? ((Relation) c->p[0])->rd_rel->relpersistence == RELPERSISTENCE_TEMP : op == 4 ? ((Relation) c->p[0])->rd_index->indisvalid : sift_index_ready((Relation) c->p[0]);
	case 7: case 8: case 9: return op == 7 ? (uint64) (int64) sift_maintenance_naptime : op == 8 ? (sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && ((Relation) c->p[0])->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(c->p[0])) : TransactionIdIsCurrentTransactionId((TransactionId) c->u[0]);
	case 10: case 11: case 12: case 13: return op == 10 ? sift_catmemo_begin(&track_memo_ring) : op == 11 ? sift_catmemo_valid(&track_memo_ring, c->u[0]) : op == 12 ? (uint64) SIFT_CATMEMO_SLOT(track_memo_ring, 8) : sift_quarantine_skips((Relation) c->p[0], SIFT_SKIP_WRITE);
	case 14: case 15: case 16: case 17: return op == 14 ? GetTopTransactionIdIfAny() : op == 15 ? (uint64) GetCurrentStatementStartTimestamp() : op == 16 ? sift_xact_is_pre_end((XactEvent) c->i[0]) : (uint64) (uintptr_t) orphan_shm_get();
	case 18:
		if (c->i[0] == 0)
			SpinLockAcquire(&((OrphanShm *) c->p[0])->lock);
		else
			SpinLockRelease(&((OrphanShm *) c->p[0])->lock);
		return 0;
	case 19: return (c->i[0] = MyProcPid, c->i[1] = MyProcNumber, c->b[0] = IsUnderPostmaster, c->b[1] = IsParallelWorker(), c->b[2] = sift_async_maintenance, c->b[3] = IsInParallelMode(), MyDatabaseId);
	case 20:
		if (c->i[0] == 0) {
			r3_orphan_worker_owns_slot = c->b[0];
			r3_my_slot_idx = (int) c->i[1];
		} else if (c->i[0] == 1)
			r3_worker_cx = c->p[0];
		else
			r3_orphan_worker_exit(0, (Datum) 0);
		return (uint64) (uintptr_t) r3_worker_cx;
	case 21: {
		Relation	idx = c->p[0];
		c->b[0] = sift_col_is_index(idx) && sift_maint_worker_options(idx) && !sift_index_quarantined(idx) && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
		c->b[1] = idx->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(idx) && !sift_index_quarantined(idx) && sift_col_format_major(idx) == SIFT_FORMAT_MAJOR && sift_col_track_on(idx);
		return (c->p[1] = (void *) RelationGetRelationName(idx), idx->rd_rel->relkind);
	}
	case 22: {
		Relation	idx = c->p[0];
		c->u[1] = sift_vacuum_rewrite_cap(), c->u[2] = sift_limit(merge_fanin, MERGE_MAX_FANIN);
		c->u[3] = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
		return (c->i[0] = sift_vacuum_rewrite_limit, c->i[1] = max_wal_size_mb, c->i[2] = max_parallel_maintenance_workers, c->i[3] = idx ? sift_col_options(idx)->dead_rewrite_pct : 0, c->b[0] = idx ? sift_col_is_index(idx) : false, c->b[1] = idx && c->b[0] ? sift_col_key_cut(sift_col_rel(idx)) : false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, c->i[4] > 0 ? (int) c->i[4] : 1, c->i[5] > 0 ? (int) c->i[5] : 1));
	}
	case 23:
		if (c->i[0] == 0) {
			SiftTombLog *l = c->p[0];
			return (*(SiftTombChan *) c->p[1] = l->chan, c->u[1] = l->gen, c->u[2] = l->foldable, c->u[3] = l->foldable_dv, c->b[0] = l->fold_due, l->dvecs);
		}
		((SiftTombLog *) c->p[0])->foldable = c->u[0];
		((SiftTombLog *) c->p[0])->foldable_dv = c->u[1];
		((SiftTombLog *) c->p[0])->fold_due = c->b[0];
		return 0;
	case 24: {
		Relation	idx = c->p[0];
		for (int i = 0; i < RelationGetDescr(idx)->natts; i++)
			if (TupleDescAttr(RelationGetDescr(idx), i)->atttypid == JSONBOID)
				return 1;
		return 0;
	}
	case 25:
		if (c->i[0] == 0) {
			((FunctionCallInfo) c->p[0])->isnull = true;
			return 0;
		}
#ifdef SIFT_TESTING
		c->b[0] = sift_test_no_track, c->b[1] = sift_test_no_supersede, c->b[2] = sift_test_col_record_partitions, c->b[3] = sift_test_col_net;
#else
		c->b[0] = c->b[1] = false, c->b[2] = c->b[3] = true;
#endif
		return 0;
	case 30: {
		const SiftMetaPageData *m = c->p[0];
		return (c->u[1] = m->high_water, c->u[2] = m->shrink_blocked, c->i[1] = m->last_shrink, c->i[2] = m->maint_requested_at, 0);
	}
	case 31:
		((SiftMemTracker *) c->p[0])->parent = c->p[1];
		return 0;
	default: return 0;
	}
}
bool sift_col_maint_make_room(Relation index) { return sift_mops_make_room(&maint_col_ops, index); }
bool sift_r3_trk_index_ready(void *index) { return sift_index_ready((Relation) index); }
PGDLLEXPORT Datum sift_col_repair(PG_FUNCTION_ARGS) { CF_RET(NULL, Datum, (Datum) 0, sift_rs_col_maint_sql(3, fcinfo, &_cf_o, &_sift_eb)); }
PGDLLEXPORT Datum sift_col_promote(PG_FUNCTION_ARGS) { return sift_mops_sql_promote(&maint_col_ops, fcinfo); }
PGDLLEXPORT Datum sift_col_merge(PG_FUNCTION_ARGS) { return sift_mops_sql_merge(&maint_col_ops, fcinfo); }
PG_FUNCTION_INFO_V1(sift_col_stamps);
Datum sift_col_stamps(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_col_stamps_sql(fcinfo, &_sift_eb));
	return (Datum) 0;
}
PG_FUNCTION_INFO_V1(sift_col_track_convert);
Datum sift_col_track_convert(PG_FUNCTION_ARGS) {
	int			n = 0;
	SIFT_RS_CALL(NULL, sift_rs_col_track_convert(&n, &_sift_eb));
	PG_RETURN_INT32(n);
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_drop_stats);
Datum sift_test_col_drop_stats(PG_FUNCTION_ARGS) {
	const SiftDropStats *s = &sift_drop_stats;
	TupleDesc	desc;
	Datum		v[] = {Int64GetDatum(s->events), Int64GetDatum(s->owners), Int64GetDatum(s->deferred), Int64GetDatum(s->unique_heaps), Int64GetDatum(s->cleanups), Int64GetDatum(s->runs), Int64GetDatum(s->temp_read), Int64GetDatum(s->temp_written), Int64GetDatum(s->queued + sift_rs_col_track_concurrent_valid()), Int64GetDatum(s->peak_bytes)};
	bool		nl[lengthof(v)] = {false};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (PG_GETARG_BOOL(0))
		sift_drop_stats = (SiftDropStats){.queued = s->queued};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, nl)));
}
#endif
Datum sift_col_f1_track_old_rows(PG_FUNCTION_ARGS) {
	TriggerData *td = CALLED_AS_TRIGGER(fcinfo) ? (TriggerData *) fcinfo->context : NULL;
	TrackTriggerEventC ev = {0};
	if (td != NULL) {
		ev = (TrackTriggerEventC){.called_as_trigger = true, .fired_after = TRIGGER_FIRED_AFTER(td->tg_event), .fired_for_row = TRIGGER_FIRED_FOR_ROW(td->tg_event), .fired_by_insert = TRIGGER_FIRED_BY_INSERT(td->tg_event), .fired_by_update = TRIGGER_FIRED_BY_UPDATE(td->tg_event), .has_oldtable = td->tg_oldtable != NULL, .hot_new = TRIGGER_FIRED_FOR_ROW(td->tg_event) && TRIGGER_FIRED_BY_UPDATE(td->tg_event) && td->tg_newtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data), .trig_is_heap_only = TRIGGER_FIRED_FOR_ROW(td->tg_event) && td->tg_trigtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data), .tg_oid = td->tg_trigger->tgoid, .tg_relid = RelationGetRelid(td->tg_relation), .tg_relation = td->tg_relation, .tg_trigtuple = td->tg_trigtuple, .tg_oldtable = td->tg_oldtable, .tg_updatedcols = td->tg_updatedcols};
		if (ev.fired_for_row && td->tg_trigtuple != NULL && ItemPointerIsValid(&td->tg_trigtuple->t_self)) {
			ev.trig_blk = ItemPointerGetBlockNumber(&td->tg_trigtuple->t_self);
			ev.trig_off = ItemPointerGetOffsetNumber(&td->tg_trigtuple->t_self);
		}
	}
	SIFT_RS_CALL(NULL, sift_rs_col_f1_track_old_rows(&ev, &_sift_eb));
	return PointerGetDatum(NULL);
}
