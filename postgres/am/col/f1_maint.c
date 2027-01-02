#include "table/f1/ffi.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/spi.h"
#include "partitioning/partdesc.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/lock.h"
#include "storage/procarray.h"
#include "utils/partcache.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/span.h"
#include "postgres/callbacks/am.h"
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
typedef struct OrphanDbSlot {
	Oid db;
	uint32 state;
	int32 worker_pid, procno;
	TimestampTz claim_ts;
	uint64 seq;
	TimestampTz fired_at;
	TransactionId xids[ORPHAN_PENDING_XIDS];
	int nxids;
} OrphanDbSlot;
typedef struct OrphanShm {
	slock_t lock;
	OrphanDbSlot slots[ORPHAN_SHM_SLOTS];
} OrphanShm;
typedef struct TrackTriggerC {
	Oid oid, relid;
} TrackTriggerC;
typedef struct TrackTriggerEventC {
	bool called_as_trigger, fired_after, fired_for_row, fired_by_insert, fired_by_update, has_oldtable, hot_new, trig_is_heap_only;
	Oid tg_oid, tg_relid;
	uint32 trig_blk;
	uint16 trig_off, _pad0;
	void *tg_relation, *tg_trigtuple, *tg_oldtable;
	const void *tg_updatedcols;
} TrackTriggerEventC;
typedef struct R3RootsCtx {
	Relation index, heap;
	bool found;
} R3RootsCtx;
typedef struct R3HeapDead {
	IndexFetchTableData *scan;
	TupleTableSlot *slot;
	BlockNumber nblocks;
	SiftDirSnapshot *snap;
	int *ord;
	MemoryContext scx;
} R3HeapDead;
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
static void orphan_shm_init(SIFT_DSM_INIT_ARGS) {
	memset(ptr, 0, sizeof(OrphanShm));
	SpinLockInit(&((OrphanShm *)ptr)->lock);
}
static OrphanShm *orphan_shm_get(void) {
	if (!orphan_shm_ptr && !orphan_shm_unavail) {
		orphan_shm_ptr = sift_dsm_try(ORPHAN_SHM_NAME, sizeof(OrphanShm), orphan_shm_init);
		orphan_shm_unavail = !orphan_shm_ptr;
	}
	return orphan_shm_ptr;
}
static void r3_orphan_worker_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	OrphanShm *shm = orphan_shm_get();
	if (!shm || !r3_orphan_worker_owns_slot || r3_my_slot_idx < 0)
		return;
	SpinLockAcquire(&shm->lock);
	if (shm->slots[r3_my_slot_idx].db == MyDatabaseId && shm->slots[r3_my_slot_idx].worker_pid == MyProcPid)
		shm->slots[r3_my_slot_idx].worker_pid = shm->slots[r3_my_slot_idx].procno = shm->slots[r3_my_slot_idx].state = 0;
	SpinLockRelease(&shm->lock);
	r3_orphan_worker_owns_slot = false;
	r3_my_slot_idx = -1;
}
static void r3_gone_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	SIFT_RS_CALL(NULL, sift_rs_col_track_gone_xact((int)ev, &_sift_eb));
}
static void r3_rowmemo_reset(XactEvent ev, void *a pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE)
		r3_rowmemo_hot.roots_read = false;
}
static void r3_rowmemo_inval(Datum a pg_attribute_unused(), int cid, uint32 h) {
	sift_rs_col_rows_memo_inval(cid == INDEXRELID, h);
}
bool sift_f1_maint_vac_trunc(Relation i) {
	return sift_col_options(i)->vacuum_truncate;
}
void sift_f1_maint_dv_switched(Relation i) {
	UnlockPage(i, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock);
}
static SiftStepResult r3_worker_step_cb(Oid idx, TimestampTz s pg_attribute_unused(), bool l) {
	CF_RET(NULL, int, SIFT_STEP_IDLE, sift_rs_maint_worker_step(idx, l, &_cf_o, &_sift_eb));
}
static void r3_dir_mut_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) {
	sift_rs_b2_cb_void(0, m, d, a, 0, 0);
}
static void r3_net_write_cb(Relation idx, SiftWriteTarget *wt, const void *arg) {
	sift_rs_b2_cb_void(1, idx, wt, (void *)arg, 0, 0);
}
static bool r3_mrg_mostly_dead(Relation idx, const SiftSegEntry *e) {
	return sift_rs_b2_cb_u64(0, idx, e, 0, 0, NULL) != 0;
}
static bool r3_reads_wbuf_due(Relation idx) {
	return sift_rs_b2_cb_u64(1, idx, NULL, 0, 0, NULL) != 0;
}
static bool r3_reads_fold_due(Relation idx) {
	return sift_rs_b2_cb_u64(2, idx, NULL, 0, 0, NULL) != 0;
}
static bool r3_heap_dead(const ItemPointerData *tid, void *arg) {
	R3HeapDead *h = arg;
	ItemPointerData t = *tid;
	bool ag = false, ad = false;
	return (ItemPointerGetBlockNumber(tid) >= h->nblocks) ? true : (table_index_fetch_tuple(h->scan, &t, SnapshotAny, h->slot, &ag, &ad), ad);
}
static void r3_str_root_cb(void *arg) {
	R3RootsCtx *c = arg;
	TupleDesc desc = RelationGetDescr(c->index);
	IndexInfo *info = BuildIndexInfo(c->index);
	EState *es = CreateExecutorState();
	TupleTableSlot *sl = table_slot_create(c->heap, NULL);
	TableScanDesc sc = sift_table_beginscan(c->heap, SnapshotAny, 0, NULL);
	SiftMemTracker mt;
	bool found = false;
	uint64 n = 0;
	sift_mem_init_sub(&mt, "col_roots_verify", CurrentMemoryContext, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	GetPerTupleExprContext(es)->ecxt_scantuple = sl;
	while (!found && table_scan_getnextslot(sc, ForwardScanDirection, sl)) {
		Datum vals[INDEX_MAX_KEYS];
		bool nulls[INDEX_MAX_KEYS];
		if ((++n & 255) == 0)
			sift_mem_assert_within(&mt);
		if ((n & 1023) == 0)
			sift_vacuum_delay_point();
		FormIndexDatum(info, sl, es, vals, nulls);
		for (int i = 0; !found && i < info->ii_NumIndexAttrs; i++)
			if (TupleDescAttr(desc, i)->atttypid == JSONBOID && !nulls[i]) {
				MemoryContext old = MemoryContextSwitchTo(GetPerTupleMemoryContext(es));
				JsonbValue v;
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
		if (sift_rs_b2_cb_u64(3, NULL, NULL, (int64)trig_oid, (uint64)funcoid, NULL) != 0)
			sift_col_track_delete_trigger(trig_oid);
		PopActiveSnapshot();
		CommitTransactionCommand();
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo(r3_worker_cx);
		ErrorData *ed = CopyErrorData();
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
	if (rel->rd_rel->relkind != RELKIND_PARTITIONED_TABLE)
		return false;
	PartitionKey key = RelationGetPartitionKey(rel);
	for (int i = 0; i < key->partnatts; i++)
		if (get_partition_col_attnum(key, i) == 0 || bms_is_member(get_partition_col_attnum(key, i) - FirstLowInvalidHeapAttributeNumber, updated))
			return true;
	PartitionDesc desc = RelationGetPartitionDesc(rel, true);
	for (int i = 0; i < desc->nparts; i++)
		if (!desc->is_leaf[i])
			return true;
	return false;
}
SiftStatus sift_pg_f1_dir_parts_read(void *ptr, const void *snap, uint64 *out_result, void **out_ptr, void **out_snap, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	SiftSegEntry *e = NULL;
	SiftDirPart *p = NULL;
	int n = sift_dir_parts_read(*out_ptr, snap, &e, &p);
	*out_result = (*out_ptr = e, *out_snap = p, (uint64)n));
}
SiftStatus sift_pg_f1_directory_change(void *ptr, void *ma, void *ic, int64 num, int64 num2, bool flag, SiftErrBuf *err) {
	CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = ma ? r3_dir_mut_cb : NULL, .arg = ma, .release = ic, .nrelease = (int)num, .nadd = (int)num2, .immediate = flag, .extra = InvalidBuffer}));
}
SiftStatus sift_pg_f1_col_marks_paid(void *ptr, void *snap, uint64 value, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = sift_col_marks_paid(ptr, snap, value));
}
SiftStatus sift_pg_f1_maint_bulkdelete_tomb(void *ptr, void *ptr2, void *ptr3, void *ptr4, SiftErrBuf *err) {
	CF_TRY(err, maint_bulkdelete_tomb(ptr, ptr2, ptr3 ? sift_rs_b2_fold_dead_cb : NULL, ptr3, ptr4));
}
SiftStatus sift_pg_f1_set_locktag_advisory(bool flag, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SET_LOCKTAG_ADVISORY(r3_worker_tag, MyDatabaseId, 0x51F8, 1, 2);
	*out_result = LockAcquire(&r3_worker_tag, ExclusiveLock, true, flag) != LOCKACQUIRE_NOT_AVAIL);
}
SiftStatus sift_pg_f1_lock_release(uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = LockRelease(&r3_worker_tag, ExclusiveLock, true));
}
SiftStatus sift_pg_f1_wal_snapshot_conflict(void *ptr, uint64 newest, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64)sift_wal_snapshot_conflict(ptr, InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId)newest)));
}
SiftStatus sift_pg_f1_maint_promote_n(void *ps, uint64 v, uint64 v2, void *ptr, int64 n, void *pages, int64 np, int64 n2, uint64 v3, SiftErrBuf *err) {
	CF_TRY(err, sift_maint_promote_n(ps, v, (uint32)v2, ptr, (int)n, pages, (int)np, "promoted a sealed column segment of", (TimestampTz)n2, v3));
}
SiftStatus sift_pg_f1_maint_inputs(void *ptr, void *p2, int64 n, void *p3, int64 n2, int64 n3, uint64 v, int64 n4, int64 n5, const void *p4, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintInputs mi = sift_maint_inputs(ptr, p2, (int)n);
		   sift_maint_replace_partitions(ptr, mi.gens, (int)n, p3, (int)n2, mi.release, mi.nrelease, psprintf("merged %d column segments into %d of", (int)n, (int)n2), (TimestampTz)n3, (int64)v, (int)n4, (int)n5, p4));
}
SiftStatus sift_pg_f1_maint_inputs_read(void *ptr, void *p2, int64 n, uint64 *out_result, void **out_ptr, void **out_ptr2, int64 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	*out_ptr2 = p2;
	SiftMaintInputs mi = sift_maint_inputs(*out_ptr, *out_ptr2, (int)n);
	*out_result = (*out_ptr = mi.gens, *out_ptr2 = mi.release, *out_num2 = mi.nrelease, mi.bytes));
}
SiftStatus sift_pg_f1_maint_request_worker(void *ptr, int64 k, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_maint_request_worker(ptr, (SiftWorkerKind)k));
}
SiftStatus sift_pg_f1_maint_register_worker(void *ptr, int64 n, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_maint_register_worker(ptr, (SiftWorkerKind)n));
}
SiftStatus sift_pg_f1_maint_worker_connect(uint64 v, void *ec, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_maint_worker_connect((Datum)v, ec));
}
SiftStatus sift_pg_f1_maint_stay_begin(uint64 o, int64 n, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_maint_stay_begin((Oid)o, (SiftWorkerKind)n));
}
SiftStatus sift_pg_f1_maint_worker_stay(uint64 o, int64 s, SiftErrBuf *err) {
	CF_TRY(err, sift_maint_worker_stay((Oid)o, (TimestampTz)s, r3_worker_step_cb));
}
SiftStatus sift_pg_f1_col_options(void *ptr, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (sift_col_options(ptr)->vacuum_truncate) ? (sift_maint_space_rounds(ptr, DEBUG1, (uint64)RelationGetNumberOfBlocks((Relation)ptr) * BLCKSZ), 0) : 0);
}
SiftStatus sift_pg_f1_worker_ok(void *ptr, int64 n, int64 s, SiftErrBuf *err) {
	CF_TRY(err, sift_worker_ok(ptr, (SiftJob)n, (TimestampTz)s));
}
SiftStatus sift_pg_f1_maint_enqueue_here(void *ptr, SiftErrBuf *err) {
	CF_TRY(
		err, SiftMaintReq req = {.db = MyDatabaseId, .rel = RelationGetRelid((Relation)ptr), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT};
		SiftMaintEnq enq = sift_maint_enqueue_here(&req);
		if (enq != SIFT_ENQ_UNAVAILABLE) {
			if (enq != SIFT_ENQ_COALESCED)
				sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		} else if (sift_maint_register_worker(ptr, SIFT_WK_COL_TRACK)) sift_stat_add(SIFT_STAT_MAINT_ASKS, 1));
}
SiftStatus sift_cpg_col_open_index(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_mops_open(&sift_maint_col_ops, oid, mode));
}
SiftStatus sift_pg_f1_mops_open_maintain(uint64 v, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = (void *)sift_mops_open_maintain(&sift_maint_col_ops, (Oid)v));
}
SiftStatus sift_pg_f1_mops_after_seal(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, sift_mops_after_seal(&sift_maint_col_ops, ptr, true));
}
SiftStatus sift_pg_f1_rs_f1_set_made_ring_fn(SiftErrBuf *err) {
	CF_TRY(err, sift_rs_f1_set_made_ring_fn(sift_r3_f1_made_ring_slot), sift_mops_register(&sift_maint_col_ops));
}
SiftStatus sift_pg_f1_mops_bulkdelete(void *i, void *s, void *cb, void *st, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = (void *)sift_mops_bulkdelete(&sift_maint_col_ops, i, s, (IndexBulkDeleteCallback)cb, st));
}
SiftStatus sift_pg_f1_mops_vacuumcleanup(void *i, void *s, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = (void *)sift_mops_vacuumcleanup(&sift_maint_col_ops, i, s));
}
SiftStatus sift_pg_f1_mops_promote(void *ptr, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (uint64)sift_mops_promote(&sift_maint_col_ops, ptr, false, INT_MAX));
}
SiftStatus sift_pg_f1_mops_merge_step(void *idx, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_mops_merge_step(&sift_maint_col_ops, idx, false));
}
SiftStatus sift_pg_f1_mops_cut_free_end(void *idx, SiftErrBuf *err) {
	CF_TRY(err, sift_mops_cut_free_end(&sift_maint_col_ops, idx));
}
SiftStatus sift_pg_f1_mops_rewrite(void *idx, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (uint64)(sift_mops_rewrite(&sift_maint_col_ops, idx) >= 0));
}
SiftStatus sift_pg_f1_merge_transaction(int64 workers, void *ptr, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		volatile bool merged = false;
		int w = (int)workers;
#ifdef SIFT_TESTING
		if (sift_test_col_merge_workers >= 0)
			w = Min(w, sift_test_col_merge_workers);
#endif
		maint_merge_workers = w;
		maint_after_build = true;
		PG_TRY();
		{
			merged = sift_mops_rewrite(&sift_maint_col_ops, ptr) > 0;
		}
		PG_FINALLY();
		{
			maint_merge_workers = 0;
			maint_after_build = false;
		}
		PG_END_TRY();
		*out_result = merged;
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_worker_transaction(uint64 indexoid, void *ptr, void *name, void *ws, int64 kind, uint64 *out_result, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		volatile bool failed = false;
		Oid idx = (Oid)indexoid;
		MemoryContext cx = ptr;
		const char *volatile *nm = name;
		PG_TRY();
		{
			sift_rs_b2_cb_void(2, ws, ptr, name, indexoid, (uint64)kind);
		} PG_CATCH();
		{
			sift_maint_worker_failed("sift_col", idx, *nm, cx);
			failed = true;
		} PG_END_TRY();
		*out_result = failed;
		);
}
SiftStatus sift_pg_f1_try_open_index(uint64 oid, int64 lockmode, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = (void *)sift_try_open_index((Oid)oid, (LOCKMODE)lockmode));
}
SiftStatus sift_pg_f1_wt_publish(void *ptr, void *fresh, void *wt, void *rel_p, int64 nrel, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintSwitch swd = {.old = ptr, .nold = 1, .neu = fresh};
		   sift_wt_publish(wt, &(SiftDirChange){.fn = sift_maint_switch_segments, .arg = &swd, .nadd = 1, .release = rel_p, .nrelease = (int)nrel, .extra = InvalidBuffer}));
}
SiftStatus sift_pg_f1_wt_pace_worker(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, sift_wt_pace_worker(ptr));
}
SiftStatus sift_pg_f1_store_free_stats(void *ptr, uint64 *out, int64 *n, int64 *n2, int64 *n3, int64 *n4, SiftErrBuf *err) {
	CF_TRY(err, SiftFreeStats fs = sift_store_free_stats(ptr);
		   *out = (*n = fs.blocks, *n2 = fs.reusable, *n3 = fs.records, *n4 = sift_col_index_defs(ptr)->ncols, (uint64)(uintptr_t)sift_simd_level_name(sift_cpu.active)));
}
SiftStatus sift_pg_f1_store_extent_map(void *ptr, bool flag, void *rs, SiftErrBuf *err) {
	CF_TRY(err, sift_store_extent_map(ptr, flag ? sift_rs_b2_tally_cb : sift_rs_b2_ext_cb, rs));
}
SiftStatus sift_pg_f1_col_leaf_path(void *p2, void *p3, void **o1, void **o4, SiftErrBuf *err) {
	CF_TRY(err, *o1 = (void *)sift_col_leaf_path(RelationGetDescr((Relation)p2), p3), *o4 = (void *)sift_col_leaf_type(RelationGetDescr((Relation)p2), p3));
}
SiftStatus sift_pg_f1_col_leaf_stats(void *ptr, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, const SiftColLeafStats *ls = sift_col_leaf_stats(ptr, false);
	bool fl = false;
	for (int k = 0; k < sift_col_index_defs(ptr)->ncols; k++)
		fl |= ls[k].has_ovf;
	*out = fl);
}
SiftStatus sift_pg_f1_inspect_expect(uint64 relid, const char *bm25_use, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, sift_inspect_expect((Oid)relid, "sift_col", bm25_use);
	Relation idx = sift_mops_open(&sift_maint_col_ops, (Oid)relid, AccessShareLock);
	*out = (sift_check_inspect(RelationGetRelid(idx)), idx));
}
SiftStatus sift_pg_f1_require_writable(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, sift_require_writable(ptr));
}
SiftStatus sift_pg_f1_pgstat_fetch_stat_tabentry(void *ptr, uint64 *out, int64 *n, int64 *n2, int64 *n3, SiftErrBuf *err) {
	CF_TRY(
		err, Relation heap = ptr;
		const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(RelationGetRelid(heap));
		if (tab) {
			const StdRdOptions *opt = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID ? (StdRdOptions *)heap->rd_options : NULL;
			int base = opt && opt->autovacuum.vacuum_threshold >= 0 ? opt->autovacuum.vacuum_threshold : autovacuum_vac_thresh;
			double sc = opt && opt->autovacuum.vacuum_scale_factor >= 0 ? opt->autovacuum.vacuum_scale_factor : autovacuum_vac_scale;
			*n = Max(tab->last_vacuum_time, tab->last_autovacuum_time), *n2 = (int64)Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0), *n3 = (int64)(base + sc * Max(tab->live_tuples, 0));
		} *out = tab != NULL);
}
static SiftMergePolicy col_merge_policy(Relation idx) {
	return (SiftMergePolicy){
		.tier_base = (uint64)sift_col_options(idx)->write_buffer_limit * 1024,
		.fanin = SIFT_MERGE_FANIN,
		.mostly_dead = r3_mrg_mostly_dead,
	};
}
SiftStatus sift_pg_f1_merge_pick(void *ptr, void *p2, bool f, void *p3, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, SiftMergePolicy pol = col_merge_policy(ptr);
	*out = (uint64)sift_merge_pick(ptr, &pol, p2, f, p3));
}
SiftStatus sift_pg_f1_merge_pick_dead(void *ptr, void *p2, void *p3, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, SiftMergePolicy pol = col_merge_policy(ptr);
	*out = (uint64)sift_merge_pick_dead(ptr, &pol, p2, p3));
}
SiftStatus sift_pg_f1_merge_policy(void *ptr, void **out, SiftErrBuf *err) {
	CF_TRY(err, SiftMergePolicy *hp = palloc(sizeof(SiftMergePolicy));
	*hp = col_merge_policy(ptr);
	*out = hp);
}
SiftStatus sift_pg_f1_cwbuf_decoded(void *idx, void *meta, uint64 g, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cwbuf_decoded(idx, meta, g));
}
SiftStatus sift_pg_f1_scans_paid(void *p, void *p2, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_scans_paid(p, p2));
}
SiftStatus sift_pg_f1_scans_note(void *p, void *src, SiftErrBuf *err) {
	CF_TRY(err, sift_scans_note(p, sift_col_source_meta(src)));
}
SiftStatus sift_pg_f1_reads_flush(void *p, SiftErrBuf *err) {
	CF_TRY(err, sift_reads_flush(p, r3_reads_wbuf_due, r3_reads_fold_due, NULL));
}
SiftStatus sift_pg_f1_run_in_subxact(void *ptr, void *heap, uint64 *out, SiftErrBuf *err) {
	CF_TRY(
		err, R3RootsCtx ctx = {ptr, heap, true};
		ErrorData *e = sift_run_in_subxact(r3_str_root_cb, &ctx, NULL, NULL, 0);
		if (e) {
			ereport(LOG, (errmsg("sift_col index \"%s\": the string roots of its documents could not be looked for: %s", RelationGetRelationName((Relation)ptr), e->message)));
			FreeErrorData(e);
			*out = 1;
		} else *out = ctx.found);
}
SiftStatus sift_pg_f1_table_index_fetch_begin(void *heap, uint64 *out, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out = (*out_ptr = (void *)r3_heap_dead, (uint64)(uintptr_t)sift_table_index_fetch_begin(heap)));
}
SiftStatus sift_pg_f1_run_step(void *idx, void *step, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (uint64)run_step(idx, false, r3_net_write_cb, step));
}
SiftStatus sift_pg_f1_fill_wait(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(sift_test_phase_wait(SIFT_TEST_PHASE_COL_FILL));
}
SiftStatus sift_pg_f1_merge_panic(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(elog(PANIC, "sift test: the merge stops before the segments replace the old ones"));
}
SiftStatus sift_pg_f1_refresh_gate(bool flag, SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(if (sift_test_col_merge_panic && flag) elog(PANIC, "sift test: the merge stops before the segments replace the old ones"); else if (sift_test_col_refresh_sleep_ms > 0) {
		pg_usleep(sift_test_col_refresh_sleep_ms * 1000L);
		CHECK_FOR_INTERRUPTS();
	});
}
SiftStatus sift_pg_f1_rollup_gate(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(if (sift_test_col_rollup_panic_armed || sift_test_col_merge_panic) elog(PANIC, "sift test: the merge stops before the segments replace the old ones"); else {
		if (sift_test_col_merge_error)
			ereport(ERROR, (errcode(sift_test_col_merge_error == 2 ? ERRCODE_ADMIN_SHUTDOWN : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift test: the merge stops before the new segment replaces the old ones")));
		if (sift_test_col_refresh_sleep_armed > 0)
			pg_usleep(sift_test_col_refresh_sleep_armed * 1000L);
	});
}
SiftStatus sift_pg_f1_clear_point(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(SIFT_CLEAR_TEST_POINT());
}
SiftStatus sift_pg_f1_track_gate(int64 k, SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(sift_test_hold(k == 0 ? sift_test_col_track_gate : sift_test_col_track_decided_gate));
}
SiftStatus sift_pg_f1_delete_wait(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(sift_test_phase_wait(SIFT_TEST_PHASE_COL_DELETE));
}
SiftStatus sift_pg_f1_orphan_gate(uint64 *out, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		*out = 0;
#ifdef SIFT_TESTING
		SIFT_TEST_GATE(sift_test_drop_gate, 9);
		SIFT_TEST_MUTANT(2, *out = 1);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
void sift_pg_f1_test_mutant(bool *armed) {
	*armed = false;
	SIFT_TEST_MUTANT(3, *armed = true);
}
SiftStatus sift_pg_f1_private_relation(void *ptr, bool flag, void *cx, uint64 *out, void **op, void **ocx, void **op2, void **op3, void **op4, void **op5, int64 *n, int64 *n2, int64 *n3, bool *f, bool *f2,
									   SiftErrBuf *err) {
	SIFT_LEAF_TRY(*op = ptr;
	*f = flag;
	*ocx = cx;
	const SiftColRel *r = *f ? sift_col_rel_private(*op, *ocx) : sift_col_rel(*op); /* check-memory: allow no lock or catalog read before last use */
					  *out = (*op = (void *)r, *ocx = (void *)r->schema, *op2 = (void *)r->f1->policy, *op3 = (void *)&r->f1->pagg, *op4 = (void *)r->f1->cut, *op5 = (void *)r->scope_leaf, *n = r->f1->ncut,
							  *n2 = r->nscope, *n3 = r->f1->nconn, *f = sift_col_key_cut(r), *f2 = r->track, (uint64)(uintptr_t)r->scope_cols);
							  );
}
SiftStatus sift_pg_f1_relation_info(void *ptr, void *old_rel, int64 *n, void **op2, bool *f, int64 *n2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftColRel *r = sift_col_rel(ptr);
	int cl = sift_col_int_cut_leaf(r);
	*n = cl;
	if (cl >= 0) {
		const SiftColDef *d = &r->schema->cols[cl];
		*op2 = (void *)d, *f = r->name[d->attno], *n2 = sift_col_index_attno_in(ptr, d->attno, old_rel);
	});
}
SiftStatus sift_pg_f1_track_info(void *ptr, void *heap, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Relation idx = ptr;
	SiftColRel *r = sift_col_rel(idx);
	AttrNumber key = r->rowkey ? idx->rd_index->indkey.values[r->rowkey_attno - 1] : InvalidAttrNumber;
				  *out = key == InvalidAttrNumber || (sift_col_row_key_notnull(heap, key) && OidIsValid(sift_col_row_key_unique(heap, key)));
				  );
}
SiftStatus sift_pg_f1_col_track_made_before(void *snap, bool own, uint64 idx, uint64 bx, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = ((Snapshot)snap)->snapshot_type == SNAPSHOT_MVCC && (own ? sift_col_track_made_before((Oid)idx, snap) : !XidInMVCCSnapshot((TransactionId)bx, snap)));
}
SiftStatus sift_pg_f1_slot_getsomeattrs(void *slot, int64 upto, int64 cut_att, void *cut_def, bool cut_name, bool *f, int64 *n, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = slot;
	bool nl = false;
	SiftColValue v;
	slot_getsomeattrs(sl, Max((AttrNumber)upto, (AttrNumber)cut_att));
	Datum key = slot_getattr(sl, (AttrNumber)cut_att, &nl);
	*f = nl;
		   if (!nl)
		   	sift_col_datum_values(cut_def, key, cut_name, &v), *n = v.v.i);
}
SiftStatus sift_pg_f1_track_hash(uint64 idx, uint64 *out, uint64 *v, uint64 *v2, SiftErrBuf *err) {
	CF_TRY(err, *out = (sift_xact_touch(), (*v = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid)idx)), *v2 = GetSysCacheHashValue1(INDEXRELID, ObjectIdGetDatum((Oid)idx)), sift_col_track_index_live((Oid)idx))));
}
SiftStatus sift_pg_f1_item_pointer_set(void *ptr, void *tg_rel, bool hot, uint64 blk, uint64 off, bool trig_is_heap_only, void *tg_tuple, uint64 *out, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		Relation idx = ptr, tg = tg_rel;
		if (!hot) {
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber)blk, (OffsetNumber)off);
			if (trig_is_heap_only
#ifdef SIFT_TESTING
				&& !sift_test_no_chain_root
#endif
			)
				ItemPointerSetOffsetNumber(&tid, sift_chain_root(&r3_rowmemo_hot, tg, &tid));
			sift_col_tomb_hold_tid(idx, &tid);
		}
		*out = ((!hot || RelationGetIndexPredicate(idx) == NIL) && sift_conn_journal_on(idx)) ? (sift_conn_ended_row(idx, tg, tg_tuple, hot), 0) : 0;
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_col_row_key_attno(void *ptr, void *p2, void *old_rel, void *upd, bool fbu, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, Relation idx = ptr, heap = p2, oldr = old_rel;
	AttrNumber oatt = sift_col_row_key_attno(idx, oldr);
		   *out = fbu && upd != NULL && !bms_is_member(oatt - FirstLowInvalidHeapAttributeNumber, upd) && (heap->trigdesc == NULL || !heap->trigdesc->trig_update_before_row) && RelationGetIndexPredicate(idx) == NIL &&
				  sift_col_updates_supersede() && !r3_update_may_move_rows(oldr, upd));
}
SiftStatus sift_pg_f1_rowmemo_reset(SiftErrBuf *err) {
	CF_TRY(err, sift_xact_touch(), sift_xact_callback(r3_rowmemo_reset, NULL), sift_syscache_register(RELOID, r3_rowmemo_inval, (Datum)0), sift_syscache_register(INDEXRELID, r3_rowmemo_inval, (Datum)0));
}
SiftStatus sift_pg_f1_phase_visit(bool c, uint64 h, SiftErrBuf *err) {
	CF_TRY(
		err, sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count));
		sift_drop_stats.events++;
		if (!c)
			sift_keystore_note_drop((Oid)h);
		else {
			sift_drop_stats.deferred++;
			sift_xact_keep_for_statement(r3_gone_xact_cb);
		});
}
SiftStatus sift_pg_f1_xact_callback(uint64 *out, int64 *n, SiftErrBuf *err) {
	CF_TRY(err, sift_xact_callback(r3_gone_xact_cb, NULL);
	*out = IsTransactionState() ? (*n = (int64)GetCurrentStatementStartTimestamp(), sift_xact_keep_for_statement(r3_gone_xact_cb), 1) : (*n = 0, 0));
}
SiftStatus sift_pg_f1_shm_register_before_exit(SiftErrBuf *err) {
	CF_TRY(err, sift_shm_register_before_exit(r3_orphan_worker_exit, (Datum)0));
}
SiftStatus sift_pg_f1_drop_worker_drop_one_inner(uint64 t, uint64 r, uint64 f, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = r3_drop_worker_drop_one_inner((Oid)t, (Oid)r, (Oid)f));
}
SiftStatus sift_pg_f1_host_oid_scan_begin(uint64 v, uint64 hf_u, bool flag, void *wcx, uint64 *out, void **op, SiftErrBuf *err) {
	CF_TRY(
		err, Oid funcoid = (Oid)v, hf = (Oid)hf_u;
		Relation trel;
		SysScanDesc sc = OidIsValid(hf) ? sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, hf, &trel)
																								  : (trel = table_open(TriggerRelationId, AccessShareLock), systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL));
		HeapTuple tp;
		List *l = NIL;
		while (HeapTupleIsValid(tp = systable_getnext(sc))) {
			Form_pg_trigger tg = (Form_pg_trigger)GETSTRUCT(tp);
			if (tg->tgfoid == funcoid && (!flag || !OidIsValid(sift_col_track_trigger_index(tg->oid)))) {
				TrackTriggerC *t = palloc(sizeof(TrackTriggerC));
				*t = (TrackTriggerC){tg->oid, tg->tgrelid};
				l = lappend(l, t);
			}
		} systable_endscan(sc),
									 table_close(trel, AccessShareLock);
		int n = list_length(l), i = 0;
		TrackTriggerC *arr = n > 0 ? MemoryContextAlloc(wcx ? (MemoryContext)wcx : CurrentMemoryContext, mul_size((Size)n, sizeof(TrackTriggerC))) : NULL;
		foreach_ptr(TrackTriggerC, t, l) arr[i++] = *t;
		*out = (*op = arr, (uint64)n));
}
void sift_pg_f1_catmemo_begin(uint64 *out) {
	*out = sift_catmemo_begin(&track_memo_ring);
}
void sift_pg_f1_catmemo_valid(uint64 g, uint64 *out) {
	*out = sift_catmemo_valid(&track_memo_ring, g);
}
void sift_pg_f1_catmemo_slot(uint64 *out) {
	*out = (uint64)SIFT_CATMEMO_SLOT(track_memo_ring, 8);
}
void sift_pg_f1_orphan_shm_get(void **out) {
	*out = (void *)orphan_shm_get();
}
void sift_pg_f1_worker_slot(bool flag, int64 idx) {
	r3_orphan_worker_owns_slot = flag;
	r3_my_slot_idx = (int)idx;
}
void sift_pg_f1_worker_context(void *cur_cx) {
	r3_worker_cx = cur_cx;
}
void sift_pg_f1_worker_cleanup(void **out) {
	r3_orphan_worker_exit(0, (Datum)0);
	*out = (void *)r3_worker_cx;
}
void sift_pg_f1_rows_test_no_track(uint64 *out, bool *f1, bool *f2, bool *f3, bool *f4) {
#ifdef SIFT_TESTING
	*f1 = sift_test_no_track, *f2 = sift_test_no_supersede, *f3 = sift_test_col_record_partitions, *f4 = sift_test_col_net;
#else
	*f1 = *f2 = false, *f3 = *f4 = true;
#endif
	*out = 0;
}
bool sift_col_maint_make_room(Relation index) {
	return sift_mops_make_room(&sift_maint_col_ops, index);
}
PGDLLEXPORT Datum sift_col_repair(PG_FUNCTION_ARGS) {
	CF_RET(NULL, Datum, (Datum)0, sift_rs_col_maint_sql(3, fcinfo, &_cf_o, &_sift_eb));
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_drop_stats);
Datum sift_test_col_drop_stats(PG_FUNCTION_ARGS) {
	const SiftDropStats *s = &sift_drop_stats;
	TupleDesc desc;
	Datum v[] = {Int64GetDatum(s->events),		 Int64GetDatum(s->owners),		 Int64GetDatum(s->deferred),
				 Int64GetDatum(s->unique_heaps), Int64GetDatum(s->cleanups),	 Int64GetDatum(s->runs),
				 Int64GetDatum(s->temp_read),	 Int64GetDatum(s->temp_written), Int64GetDatum(s->queued + sift_rs_col_track_concurrent_valid()),
				 Int64GetDatum(s->peak_bytes)};
	bool nl[lengthof(v)] = {false};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (PG_GETARG_BOOL(0))
		sift_drop_stats = (SiftDropStats){.queued = s->queued};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, nl)));
}
#endif
void sift_col_f1_unpack_trigger(FunctionCallInfo fcinfo, TrackTriggerEventC *ev);
void sift_col_f1_unpack_trigger(FunctionCallInfo fcinfo, TrackTriggerEventC *ev) {
	TriggerData *td = CALLED_AS_TRIGGER(fcinfo) ? (TriggerData *)fcinfo->context : NULL;
	*ev = (TrackTriggerEventC){0};
	if (td) {
		*ev = (TrackTriggerEventC){.called_as_trigger = true,
								   .fired_after = TRIGGER_FIRED_AFTER(td->tg_event),
								   .fired_for_row = TRIGGER_FIRED_FOR_ROW(td->tg_event),
								   .fired_by_insert = TRIGGER_FIRED_BY_INSERT(td->tg_event),
								   .fired_by_update = TRIGGER_FIRED_BY_UPDATE(td->tg_event),
								   .has_oldtable = td->tg_oldtable != NULL,
								   .hot_new = TRIGGER_FIRED_FOR_ROW(td->tg_event) && TRIGGER_FIRED_BY_UPDATE(td->tg_event) && td->tg_newtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data),
								   .trig_is_heap_only = TRIGGER_FIRED_FOR_ROW(td->tg_event) && td->tg_trigtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data),
								   .tg_oid = td->tg_trigger->tgoid,
								   .tg_relid = RelationGetRelid(td->tg_relation),
								   .tg_relation = td->tg_relation,
								   .tg_trigtuple = td->tg_trigtuple,
								   .tg_oldtable = td->tg_oldtable,
								   .tg_updatedcols = td->tg_updatedcols};
		if (ev->fired_for_row && td->tg_trigtuple != NULL && ItemPointerIsValid(&td->tg_trigtuple->t_self)) {
			ev->trig_blk = ItemPointerGetBlockNumber(&td->tg_trigtuple->t_self);
			ev->trig_off = ItemPointerGetOffsetNumber(&td->tg_trigtuple->t_self);
		}
	}
}
SiftStatus sift_cpg_tomb_append(Relation r, SiftTombLog *l, uint64 k, TransactionId x, CommandId c, uint8 kd, uint16 f, uint32 v, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_append(r, l, k, x, c, kd, f, v));
}
SiftStatus sift_cpg_tomb_set_chan(Relation r, SiftTombLog *l, const SiftTombChan *ch, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_set_chan(r, l, ch));
}
SiftStatus sift_r3_require_stats_reader(const char *what, SiftErrBuf *err) {
	CF_TRY(err, sift_require_stats_reader(what));
}
SiftStatus sift_r3_conn_specs_try(void *index, void **out_specs, SiftErrBuf *err) {
	CF_TRY(err, (*out_specs = sift_conn_specs(index)));
}
SiftStatus sift_r3_lock_log_waiting_try(uint32 relid, int count, const char *detail, SiftErrBuf *err) {
	CF_TRY(err, ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", count, sift_rel_label((Oid)relid), detail))));
}
SiftStatus sift_cm_option_notice(const void *n, const void *o, SiftErrBuf *eb) {
	CF_TRY(eb, (void)(n ? sift_relopt_alias_notice(o, n) : sift_relopt_removed_notice(o), 0));
}
SiftStatus sift_r3_col_ambuild_run_try(void *p0, void *heap, void *p2, void *p3, void **out_res, SiftErrBuf *err) {
	CF_TRY(err, const SiftColFormatOps *ops = p0;
	IndexInfo *info = p3;
		   if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(p2)))
		   	ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(p2))));
		   (*out_res = ops->ambuild(heap, p2, info)), sift_tbl_track_reindex_build(RelationGetRelid((Relation)p2), info->ii_Concurrent));
}
SiftStatus sift_cm_estimate_cost(void *p1, void *st, void *tot, void *sel, void *cor, uint64 u0, void *root, double lc, SiftErrBuf *eb) {
	CF_TRY(eb, IndexPath *path = p1;
	Relation idx = index_open(path->indexinfo->indexoid, AccessShareLock);
	bool q = sift_quarantine_cost(idx, path->indexinfo->pages, st, tot, sel, cor, (double *)(uintptr_t)u0);
		   const SiftColFormatOps *iops = q ? NULL : sift_col_ops(idx);
		   index_close(idx, NoLock);
		   if (!q)
		   	(void)(iops->amcostestimate(root, path, lc, st, tot, sel, cor, (double *)(uintptr_t)u0), (path->path.pathkeys == NIL ? (*(double *)cor = 0.0) : 0.0)));
}
SiftStatus sift_cm_names_table_options(void **out_p0, void **out_p1, void **out_p2, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(
		eb, SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE "
									   "name IN ('connect', 'scope') ORDER BY 1, 2",
									   true, 0) == SPI_OK_SELECT,
						   "%s", "sift: table options failed");
		Oid *rels = SPI_processed > 0 ? palloc_array(Oid, (Size)SPI_processed) : NULL;
		char **names = SPI_processed > 0 ? palloc_array(char *, (Size)SPI_processed) : NULL, **vals = SPI_processed > 0 ? palloc_array(char *, (Size)SPI_processed) : NULL; for (uint64 i = 0; i < SPI_processed; i++) {
			bool nl;
			rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl));
			(names[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 2)), (vals[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 3));
		}((*out_p0 = rels), (*out_p1 = names), (*out_p2 = vals), (*out_i0 = (int64)SPI_processed)));
}
static SiftStatus names_spi_update(void *sql, int n, Oid *at, Datum *vs, SiftErrBuf *eb) {
	CF_TRY(eb, SIFT_INVARIANT(SPI_execute_with_args(sql, n, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed"));
}
SiftStatus sift_cm_names_update_oid_text_text(uint64 relid, void *p1, void *p2, void *sql, SiftErrBuf *eb) {
	Oid at[3] = {OIDOID, TEXTOID, TEXTOID};
	Datum vs[3] = {ObjectIdGetDatum((Oid)relid), CStringGetTextDatum(p1), CStringGetTextDatum(p2)};
	return names_spi_update(sql, 3, at, vs, eb);
}
SiftStatus sift_cm_names_update_text_oid_text(void *p1, uint64 relid, void *p2, void *sql, SiftErrBuf *eb) {
	Oid at[3] = {TEXTOID, OIDOID, TEXTOID};
	Datum vs[3] = {CStringGetTextDatum(p1), ObjectIdGetDatum((Oid)relid), CStringGetTextDatum(p2)};
	return names_spi_update(sql, 3, at, vs, eb);
}
SiftStatus sift_cm_names_update_text_text(void *p1, void *p2, void *sql, SiftErrBuf *eb) {
	Oid at[2] = {TEXTOID, TEXTOID};
	Datum vs[2] = {CStringGetTextDatum(p1), CStringGetTextDatum(p2)};
	return names_spi_update(sql, 2, at, vs, eb);
}
const SiftColOptions *sift_col_options(Relation index) {
	static SiftColOptions defaults = {.compact_l0_threshold = -1,
									  .dead_scale_factor = -1,
									  .write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
									  .dead_rewrite_pct = SIFT_COL_DEAD_AUTO,
									  .rollup_on_demand = true,
									  .vacuum_truncate = true,
									  .cluster_advice = true,
									  .dict_lookup = SIFT_COL_DICT_AUTO,
									  .cube_minmax = true,
									  .key_table = true,
									  .superunit = SIFT_SUPER_DEFAULT_FAN};
	if (index->rd_options && index->rd_rel->relam == sift_catalog()->col_am)
		return (const SiftColOptions *)index->rd_options;
	defaults.write_buffer_limit = (int)sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}
