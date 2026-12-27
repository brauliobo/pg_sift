/*
 * src/host_pg/f1_pg_maint.c - PostgreSQL leaves and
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
SiftStatus sift_pg_f1_dir_parts_read(void *ptr, void *snap, uint64 *out_result, void **out_ptr, void **out_snap, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr; *out_snap = snap;
	SiftSegEntry *e = NULL;
	SiftDirPart *p = NULL;
	int			n = sift_dir_parts_read(*out_ptr, *out_snap, &e, &p);
	*out_result = (*out_ptr = e, *out_snap = p, (uint64) n));
}
SiftStatus sift_pg_f1_dir_part_replace(void *ptr, int64 num, void *ptr2, int64 num2, void *ptr3, SiftErrBuf *err) { CF_TRY(err, sift_dir_part_replace(ptr, (int) num, ptr2, (int) num2, ptr3)); }
SiftStatus sift_pg_f1_dir_alloc(int64 ansegs, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_dir_alloc((int) ansegs)); }
SiftStatus sift_pg_f1_directory_change(void *ptr, void *ma, void *ic, int64 num, int64 num2, bool flag, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = ma ? r3_dir_mut_cb : NULL, .arg = ma, .release = ic, .nrelease = (int) num, .nadd = (int) num2, .immediate = flag, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_col_log_header(bool flag, void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) (flag ? sift_col_log_header(ptr) : sift_col_log(ptr))); }
SiftStatus sift_pg_f1_col_log_create(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_col_log_create(ptr)); }
SiftStatus sift_pg_f1_tomb_sync_all(void *ptr, void *log, SiftErrBuf *err) { CF_TRY(err, sift_tomb_sync_all(ptr, log)); }
SiftStatus sift_pg_f1_tomb_walk_begin(void *ptr, void *log, SiftErrBuf *err) { CF_TRY(err, sift_tomb_walk_begin(ptr, log)); }
SiftStatus sift_pg_f1_tomb_walk_next(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_tomb_walk_next(ptr)); }
SiftStatus sift_pg_f1_tomb_walk_next_rec(void *ws, void *ptr, uint64 *out_result, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, uint32		n = 0;
	void	   *e = sift_tomb_walk_next_rec(ws, ptr, &n);
	*out_result = (*out_value = n, (uint64) (uintptr_t) e));
}
SiftStatus sift_pg_f1_tomb_walk_end(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_tomb_walk_end(ptr)); }
SiftStatus sift_pg_f1_tomb_each_begin(void *ptr, void *log, SiftErrBuf *err) { CF_TRY(err, sift_tomb_each_begin(ptr, log, CurrentMemoryContext)); }
SiftStatus sift_pg_f1_tomb_each_next(void *ptr, uint64 *out_result, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, uint32		n = 0;
	const void *a = sift_tomb_each_next(ptr, &n);
	*out_result = (*out_value = n, (uint64) (uintptr_t) a));
}
SiftStatus sift_pg_f1_tomb_each_end(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_tomb_each_end(ptr)); }
SiftStatus sift_pg_f1_tomb_append_many(void *ws, void *ptr, void *ents, int64 num, SiftErrBuf *err) { CF_TRY(err, sift_tomb_append_many(ws, ptr, ents, (int) num)); }
SiftStatus sift_pg_f1_tomb_find_seg(void *snap, void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_tomb_find_seg(snap) != NULL ? sift_tomb_entries(ptr, snap) : 0); }
SiftStatus sift_pg_f1_tomb_set_format(void *ptr, uint64 fmt, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_set_format(ptr, (uint8) fmt);
	CacheInvalidateRelcache(ptr));
}
SiftStatus sift_pg_f1_col_marks_paid(void *ptr, void *snap, uint64 value, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_marks_paid(ptr, snap, value)); }
SiftStatus sift_pg_f1_maint_bulkdelete_tomb(void *ptr, void *ptr2, void *ptr3, void *ptr4, SiftErrBuf *err) { CF_TRY(err, maint_bulkdelete_tomb(ptr, ptr2, ptr3 ? sift_rs_b2_fold_dead_cb : NULL, ptr3, ptr4)); }
SiftStatus sift_pg_f1_conditional_lock_relation_oid(uint64 heapoid, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ConditionalLockRelationOid((Oid) heapoid, (LOCKMODE) num)); }
SiftStatus sift_pg_f1_lock_relation_oid(uint64 value, int64 num, SiftErrBuf *err) { CF_TRY(err, LockRelationOid((Oid) value, (LOCKMODE) num)); }
SiftStatus sift_pg_f1_set_locktag_advisory(bool flag, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SET_LOCKTAG_ADVISORY(r3_worker_tag, MyDatabaseId, 0x51F8, 1, 2);
	*out_result = LockAcquire(&r3_worker_tag, ExclusiveLock, true, flag) != LOCKACQUIRE_NOT_AVAIL);
}
SiftStatus sift_pg_f1_lock_release(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = LockRelease(&r3_worker_tag, ExclusiveLock, true)); }
SiftStatus sift_pg_f1_wal_snapshot_conflict(void *ptr, uint64 newest, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_wal_snapshot_conflict(ptr, InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId) newest))); }
SiftStatus sift_pg_f1_get_oldest_non_removable_transaction_id(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = GetOldestNonRemovableTransactionId(NULL)); }
SiftStatus sift_pg_f1_get_top_transaction_id(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = GetTopTransactionId()); }
SiftStatus sift_pg_f1_col_stmt_cid(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_stmt_cid()); }
SiftStatus sift_pg_f1_maint_promote_n(void *ps, uint64 value, uint64 value2, void *ptr, int64 num, void *pages, int64 npages, int64 num2, uint64 value3, SiftErrBuf *err) { CF_TRY(err, sift_maint_promote_n(ps, value, (uint32) value2, ptr, (int) num, pages, (int) npages, "promoted a sealed column segment of", (TimestampTz) num2, value3)); }
SiftStatus sift_pg_f1_maint_inputs(void *ptr, void *ptr2, int64 num, void *ptr3, int64 num2, int64 num3, uint64 value, int64 num4, int64 num5, void *ptr4, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintInputs mi = sift_maint_inputs(ptr, ptr2, (int) num);
	sift_maint_replace_partitions(ptr, mi.gens, (int) num, ptr3, (int) num2, mi.release, mi.nrelease, psprintf("merged %d column segments into %d of", (int) num, (int) num2), (TimestampTz) num3, (int64) value, (int) num4, (int) num5, ptr4));
}
SiftStatus sift_pg_f1_maint_inputs_read(void *ptr, void *ptr2, int64 num, uint64 *out_result, void **out_ptr, void **out_ptr2, int64 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr; *out_ptr2 = ptr2;
	SiftMaintInputs mi = sift_maint_inputs(*out_ptr, *out_ptr2, (int) num);
	*out_result = (*out_ptr = mi.gens, *out_ptr2 = mi.release, *out_num2 = mi.nrelease, mi.bytes));
}
SiftStatus sift_pg_f1_maint_request_worker(void *ptr, int64 work_kind, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maint_request_worker(ptr, (SiftWorkerKind) work_kind)); }
SiftStatus sift_pg_f1_maint_register_worker(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maint_register_worker(ptr, (SiftWorkerKind) num)); }
SiftStatus sift_pg_f1_maint_worker_connect(uint64 value, void *errctx, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maint_worker_connect((Datum) value, errctx)); }
SiftStatus sift_pg_f1_maint_stay_begin(uint64 indexoid, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maint_stay_begin((Oid) indexoid, (SiftWorkerKind) num)); }
SiftStatus sift_pg_f1_maint_worker_stay(uint64 indexoid, int64 start, SiftErrBuf *err) { CF_TRY(err, sift_maint_worker_stay((Oid) indexoid, (TimestampTz) start, r3_worker_step_cb)); }
SiftStatus sift_pg_f1_maint_orphan_sweep(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_maint_orphan_sweep(ptr)); }
SiftStatus sift_pg_f1_col_options(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (sift_col_options(ptr)->vacuum_truncate) ? (sift_maint_space_rounds(ptr, NULL, DEBUG1, (uint64) RelationGetNumberOfBlocks((Relation) ptr) * BLCKSZ), 0) : 0); }
SiftStatus sift_pg_f1_maint_shrink_target(void *ptr, uint64 *out_result, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maint_shrink_target(ptr, out_num)); }
SiftStatus sift_pg_f1_maintenance_busy(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_maintenance_busy(ptr)); }
SiftStatus sift_pg_f1_recycle(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_recycle(ptr)); }
SiftStatus sift_pg_f1_worker_ok(void *ptr, int64 num, int64 start, SiftErrBuf *err) { CF_TRY(err, sift_worker_ok(ptr, (SiftJob) num, (TimestampTz) start)); }
SiftStatus sift_pg_f1_maint_enqueue_here(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintReq req = {.db = MyDatabaseId, .rel = RelationGetRelid((Relation) ptr), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT};
	SiftMaintEnq enq = sift_maint_enqueue_here(&req);
	if (enq != SIFT_ENQ_UNAVAILABLE) {
		if (enq != SIFT_ENQ_COALESCED)
		sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
	} else if (sift_maint_register_worker(ptr, SIFT_WK_COL_TRACK))
	sift_stat_add(SIFT_STAT_MAINT_ASKS, 1));
}
SiftStatus sift_pg_f1_mops_open(uint64 indexoid, int64 lock, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_mops_open(&maint_col_ops, (Oid) indexoid, (LOCKMODE) lock)); }
SiftStatus sift_pg_f1_mops_open_maintain(uint64 value, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_mops_open_maintain(&maint_col_ops, (Oid) value)); }
SiftStatus sift_pg_f1_mops_after_seal(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_mops_after_seal(&maint_col_ops, ptr, true)); }
SiftStatus sift_pg_f1_rs_f1_set_made_ring_fn(SiftErrBuf *err) { CF_TRY(err, sift_rs_f1_set_made_ring_fn(sift_r3_f1_made_ring_slot), sift_mops_register(&maint_col_ops)); }
SiftStatus sift_pg_f1_mops_bulkdelete(void *info, void *stats, void *cb, void *st, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_mops_bulkdelete(&maint_col_ops, info, stats, (IndexBulkDeleteCallback) cb, st)); }
SiftStatus sift_pg_f1_mops_vacuumcleanup(void *info, void *stats, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_mops_vacuumcleanup(&maint_col_ops, info, stats)); }
SiftStatus sift_pg_f1_mops_promote(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_mops_promote(&maint_col_ops, ptr, false, INT_MAX)); }
SiftStatus sift_pg_f1_mops_merge_step(void *idx, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_mops_merge_step(&maint_col_ops, idx, false)); }
SiftStatus sift_pg_f1_mops_cut_free_end(void *idx, SiftErrBuf *err) { CF_TRY(err, sift_mops_cut_free_end(&maint_col_ops, idx)); }
SiftStatus sift_pg_f1_mops_rewrite(void *idx, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (sift_mops_rewrite(&maint_col_ops, idx) >= 0)); }
SiftStatus sift_pg_f1_merge_transaction(int64 workers, void *ptr, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		volatile bool merged = false;
		int			w = (int) workers;
#ifdef SIFT_TESTING
		if (sift_test_col_merge_workers >= 0)
		w = Min(w, sift_test_col_merge_workers);
#endif
		maint_merge_workers = w;
		maint_after_build = true;
		PG_TRY();
		{
			merged = sift_mops_rewrite(&maint_col_ops, ptr) > 0;
		}
		PG_FINALLY();
		{
			maint_merge_workers = 0;
			maint_after_build = false;
		}
		PG_END_TRY();
		*out_result = merged;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_set_current_statement_start_timestamp(SiftErrBuf *err) {
	CF_TRY(err, SetCurrentStatementStartTimestamp();
	StartTransactionCommand());
}
SiftStatus sift_pg_f1_commit_transaction_command(SiftErrBuf *err) { CF_TRY(err, CommitTransactionCommand()); }
SiftStatus sift_pg_f1_command_counter_increment(SiftErrBuf *err) { CF_TRY(err, CommandCounterIncrement()); }
SiftStatus sift_pg_f1_active_snapshot_set(bool flag, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, if (flag && ActiveSnapshotSet())
	{ *out_result = 0; goto done; }
	PushActiveSnapshot(GetTransactionSnapshot());
	*out_result = 1;
	done: );
}
SiftStatus sift_pg_f1_pop_active_snapshot(SiftErrBuf *err) { CF_TRY(err, PopActiveSnapshot()); }
SiftStatus sift_pg_f1_prevent_command_if_read_only(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, PreventCommandIfReadOnly(ptr);
	PreventCommandDuringRecovery(ptr));
}
SiftStatus sift_pg_f1_worker_transaction(uint64 indexoid, void *ptr, void *name, void *ws, int64 kind, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		volatile bool failed = false;
		Oid			idx = (Oid) indexoid;
		MemoryContext cx = ptr;
		const char *volatile *nm = name;
		PG_TRY();
		{
			sift_rs_b2_cb_void(2, ws, ptr, name, indexoid, (uint64) kind);
		}
		PG_CATCH();
		{
			sift_maint_worker_failed("sift_col", idx, *nm, cx);
			failed = true;
		}
		PG_END_TRY();
		*out_result = failed;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_try_open_index(uint64 oid, int64 lockmode, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_try_open_index((Oid) oid, (LOCKMODE) lockmode)); }
SiftStatus sift_pg_f1_try_index_open(uint64 indexoid, int64 num, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) try_index_open((Oid) indexoid, (LOCKMODE) num)); }
SiftStatus sift_pg_f1_try_relation_open(uint64 oindex, int64 num, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) try_relation_open((Oid) oindex, (LOCKMODE) num)); }
SiftStatus sift_pg_f1_index_get_relation(uint64 indexoid, bool flag, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = IndexGetRelation((Oid) indexoid, flag)); }
SiftStatus sift_pg_f1_col_open_heap_briefly(void *ptr, int64 lockmode, void *what, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_open_heap_briefly(ptr, (LOCKMODE) lockmode, what)); }
SiftStatus sift_pg_f1_wt_publish(void *ptr, void *fresh, void *wt, void *rel_p, int64 nrel, SiftErrBuf *err) {
	CF_TRY(err, SiftMaintSwitch swd = {.old = ptr, .nold = 1, .neu = fresh};
	sift_wt_publish(wt, &(SiftDirChange){.fn = sift_maint_switch_segments, .arg = &swd, .nadd = 1, .release = rel_p, .nrelease = (int) nrel, .extra = InvalidBuffer}));
}
SiftStatus sift_pg_f1_wt_pace_worker(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_wt_pace_worker(ptr)); }
SiftStatus sift_pg_f1_colk_segment_bound(void *seg, bool hi, void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_colk_segment_bound(seg, hi, ptr)); }
SiftStatus sift_pg_f1_colk_aim_rows(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_colk_aim_rows(ptr)); }
SiftStatus sift_pg_f1_colk_heap_sbs(void *idx, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_colk_heap_sbs(idx)); }
SiftStatus sift_pg_f1_scope_report(void *ptr, void *ptr2, int64 num, uint64 value, uint64 value2, uint64 value3, uint64 value4, SiftErrBuf *err) { CF_TRY(err, sift_scope_report(ptr, ptr2, (int) num, value, value2, value3, value4)); }
SiftStatus sift_pg_f1_scope_journals_validate(SiftErrBuf *err) { CF_TRY(err, sift_scope_journals_validate()); }
SiftStatus sift_pg_f1_scope_stale_begin(void *ptr, void *cx, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_scope_stale_begin(ptr, cx)); }
SiftStatus sift_pg_f1_scope_stale(void *ptr, void *seg, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_scope_stale(ptr, seg)); }
SiftStatus sift_pg_f1_scope_floor_stale(void *st_p, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_scope_floor_stale(st_p)); }
SiftStatus sift_pg_f1_scope_stale_end(void *scope, SiftErrBuf *err) { CF_TRY(err, sift_scope_stale_end(scope)); }
SiftStatus sift_pg_f1_store_free_stats(void *ptr, uint64 *out_result, int64 *out_num, int64 *out_num2, int64 *out_num3, int64 *out_num4, SiftErrBuf *err) {
	CF_TRY(err, SiftFreeStats fs = sift_store_free_stats(ptr);
	*out_result = (*out_num = fs.blocks, *out_num2 = fs.reusable, *out_num3 = fs.records, *out_num4 = sift_col_index_defs(ptr)->ncols, (uint64) (uintptr_t) sift_simd_level_name(sift_cpu.active)));
}
SiftStatus sift_pg_f1_store_extent_map(void *ptr, bool flag, void *rs, SiftErrBuf *err) { CF_TRY(err, sift_store_extent_map(ptr, flag ? sift_rs_b2_tally_cb : sift_rs_b2_ext_cb, rs)); }
void sift_pg_f1_shrink_block_name(int64 sb_blk, void **out_result) { *out_result = (void *) sift_shrink_block_name((SiftShrinkBlock) sb_blk); }
SiftStatus sift_pg_f1_col_leaf_path(void *ptr2, void *ptr3, void **out_ptr, void **out_ptr4, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) sift_col_leaf_path(RelationGetDescr((Relation) ptr2), ptr3), *out_ptr4 = (void *) sift_col_leaf_type(RelationGetDescr((Relation) ptr2), ptr3)); }
SiftStatus sift_pg_f1_col_leaf_stats(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftColLeafStats *ls = sift_col_leaf_stats(ptr, false);
	bool		fl = false;
	for (int k = 0; k < sift_col_index_defs(ptr)->ncols; k++)
	fl |= ls[k].has_ovf;
	*out_result = fl);
}
SiftStatus sift_pg_f1_inspect_expect(uint64 relid, void *bm25_use, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, sift_inspect_expect((Oid) relid, "sift_col", bm25_use);
	Relation	idx = sift_mops_open(&maint_col_ops, (Oid) relid, AccessShareLock);
	*out_result = (sift_check_inspect(RelationGetRelid(idx)), (uint64) (uintptr_t) idx));
}
SiftStatus sift_pg_f1_col_index_ref(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_index_ref(ptr)); }
SiftStatus sift_pg_f1_col_final_name(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_final_name(ptr)); }
SiftStatus sift_pg_f1_require_writable(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_require_writable(ptr)); }
SiftStatus sift_pg_f1_pgstat_fetch_stat_tabentry(void *ptr, uint64 *out_result, int64 *out_num, int64 *out_num2, int64 *out_num3, SiftErrBuf *err) {
	CF_TRY(err, Relation	heap = ptr;
	const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(RelationGetRelid(heap));
	if (tab != NULL) {
		const StdRdOptions *opt = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID ? (StdRdOptions *) heap->rd_options : NULL;
		int			base = opt && opt->autovacuum.vacuum_threshold >= 0 ? opt->autovacuum.vacuum_threshold : autovacuum_vac_thresh;
		double		sc = opt && opt->autovacuum.vacuum_scale_factor >= 0 ? opt->autovacuum.vacuum_scale_factor : autovacuum_vac_scale;
		*out_num = Max(tab->last_vacuum_time, tab->last_autovacuum_time), *out_num2 = (int64) Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0), *out_num3 = (int64) (base + sc * Max(tab->live_tuples, 0));
	}
	*out_result = tab != NULL);
}
SiftStatus sift_pg_f1_construct_array(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) PointerGetDatum(construct_array(ptr, (int) num, TEXTOID, -1, false, TYPALIGN_INT))); }
void sift_pg_f1_merge_same_tier(void *pol, void *ptr, int64 num, uint64 *out_result) { *out_result = sift_merge_same_tier(pol, ptr, (int) num); }
SiftStatus sift_pg_f1_merge_pick(void *ptr, void *ptr2, bool flag, void *ptr3, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(idx)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead};
	*out_result = (uint64) (sift_merge_pick(idx, &pol, ptr2, flag, ptr3)));
}
SiftStatus sift_pg_f1_merge_pick_dead(void *ptr, void *ptr2, void *ptr3, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(idx)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead};
	*out_result = (uint64) (sift_merge_pick_dead(idx, &pol, ptr2, ptr3)));
}
SiftStatus sift_pg_f1_merge_policy(void *ptr, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(idx)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = r3_mrg_mostly_dead};
	{
		SiftMergePolicy *hp = palloc(sizeof(SiftMergePolicy));
		*hp = pol;
		{ *out_result = (void *) hp; goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_cschema_same_leaves(void *ptr, void *ptr2, void *idx, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_cschema_same_leaves(ptr, ptr2, RelationGetDescr((Relation) idx))); }
SiftStatus sift_pg_f1_cwbuf_decoded(void *idx, void *meta, uint64 seg_gen, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_cwbuf_decoded(idx, meta, seg_gen)); }
SiftStatus sift_pg_f1_scans_paid(void *ptr, void *ptr2, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_scans_paid(ptr, ptr2)); }
SiftStatus sift_pg_f1_scans_note(void *ptr, void *src, SiftErrBuf *err) { CF_TRY(err, sift_scans_note(ptr, sift_col_source_meta(src))); }
SiftStatus sift_pg_f1_reads_flush(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_reads_flush(ptr, r3_reads_wbuf_due, r3_reads_fold_due, NULL)); }
SiftStatus sift_pg_f1_colp_merge(void *ptr, void *ptr2, int64 num, int64 num2, int64 num3, bool flag, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_colp_merge(ptr, ptr2, (int) num, (int) num2, (int) num3, GetCurrentTimestamp(), flag)); }
void sift_pg_f1_cseg_dir_units(void *plain, uint64 *out_result) { *out_result = sift_cseg_dir_units(plain); }
SiftStatus sift_pg_f1_cseg_mirror_for(void *seg, int64 nlist, void **out_result, uint64 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cseg_mirror_for(seg, (int) nlist, (uint32 *) out_value)); }
SiftStatus sift_pg_f1_maint_segment_cx(void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) maint_segment_cx()); }
SiftStatus sift_pg_f1_memory_context_strdup(void *cx, void *qc, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) MemoryContextStrdup(cx, qc)); }
SiftStatus sift_pg_f1_buffer_get_block_number(int64 num, uint64 value, uint64 value2, void *ptr, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Buffer		buf = (Buffer) *out_num;
	BlockNumber blk = (BlockNumber) value;
	OffsetNumber off = (OffsetNumber) value2;
	bool		dead;
	if (!BufferIsValid(buf) || BufferGetBlockNumber(buf) != blk) {
		if (BufferIsValid(buf))
		ReleaseBuffer(buf);
		buf = ReadBuffer(ptr, blk);
	}
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	dead = off <= PageGetMaxOffsetNumber(BufferGetPage(buf)) && ItemIdIsDead(PageGetItemId(BufferGetPage(buf), off));
	LockBuffer(buf, BUFFER_LOCK_UNLOCK);
	*out_result = (*out_num = buf, dead));
}
SiftStatus sift_pg_f1_maint_release_buffer(int64 vmbuf, SiftErrBuf *err) {
	CF_TRY(err, if (BufferIsValid((Buffer) vmbuf))
	ReleaseBuffer((Buffer) vmbuf));
}
SiftStatus sift_pg_f1_run_in_subxact(void *ptr, void *heap, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, R3RootsCtx	ctx = {ptr, heap, true};
	ErrorData  *e = sift_run_in_subxact(r3_str_root_cb, &ctx, NULL, NULL, 0);
	if (e != NULL) {
		ereport(LOG, (errmsg("sift_col index \"%s\": the string roots of its documents could not be looked for: %s", RelationGetRelationName((Relation) ptr), e->message)));
		FreeErrorData(e);
		{ *out_result = 1; goto done; }
	}
	*out_result = ctx.found;
	done: );
}
SiftStatus sift_pg_f1_table_index_fetch_begin(void *heap, uint64 *out_result, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_result = (*out_ptr = (void *) r3_heap_dead, (uint64) (uintptr_t) sift_table_index_fetch_begin(heap))); }
SiftStatus sift_pg_f1_table_index_fetch_end(void *ptr, SiftErrBuf *err) { CF_TRY(err, table_index_fetch_end(ptr)); }
SiftStatus sift_pg_f1_run_step(void *idx, void *step, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) run_step(idx, false, r3_net_write_cb, step)); }
SiftStatus sift_pg_f1_repair_gate(int64 num, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		SIFT_TEST_GATE(sift_test_repair_gate, (int) num);
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_fill_wait(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_FILL);
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_test_inval(void *ptr, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		sift_col_test_inval(ptr);
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_merge_panic(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		elog(PANIC, "sift test: the merge stops before the segments replace the old ones");
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_refresh_gate(bool flag, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		if ((sift_test_col_merge_panic && flag) || (0))
		elog(PANIC, "sift test: the merge stops before the segments replace the old ones");
		else if (sift_test_col_refresh_sleep_ms > 0) {
			pg_usleep(sift_test_col_refresh_sleep_ms * 1000L);
			CHECK_FOR_INTERRUPTS();
		}
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_rollup_gate(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		if (((sift_test_col_rollup_panic_armed || sift_test_col_merge_panic)))
		elog(PANIC, "sift test: the merge stops before the segments replace the old ones");
		else {
			if (sift_test_col_merge_error)
			ereport(ERROR, (errcode(sift_test_col_merge_error == 2 ? ERRCODE_ADMIN_SHUTDOWN : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift test: the merge stops before the new segment replaces the old ones")));
			if (sift_test_col_refresh_sleep_armed > 0)
			pg_usleep(sift_test_col_refresh_sleep_armed * 1000L);
		}
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_clear_point(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		SIFT_CLEAR_TEST_POINT();
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_track_gate(int64 gate_kind, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		sift_test_hold(gate_kind == 0 ? sift_test_col_track_gate : sift_test_col_track_decided_gate);
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_delete_wait(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_DELETE);
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_orphan_gate(uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		*out_result = 0;
#ifdef SIFT_TESTING
		{
			SIFT_TEST_GATE(sift_test_drop_gate, 9);
			SIFT_TEST_MUTANT(2, *out_result = 1);
		}
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_track_wait(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		SIFT_TEST_GATE(sift_test_cleanup_gate, 11);
#endif
	} SIFT_HOST_CATCH(); return status;
}
void sift_pg_f1_test_mutant(bool *armed) {
	*armed = false;
	SIFT_TEST_MUTANT(3, *armed = true);
}
SiftStatus sift_pg_f1_private_relation(void *ptr, bool flag, void *cx, uint64 *out_result, void **out_ptr, void **out_cx, void **out_ptr2, void **out_ptr3, void **out_ptr4, void **out_ptr5, int64 *out_num, int64 *out_num2, int64 *out_num3, bool *out_flag, bool *out_flag2, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		*out_ptr = ptr; *out_flag = flag; *out_cx = cx;
		Relation	idx = *out_ptr;
		const SiftColRel *r = *out_flag ? sift_col_rel_private(idx, *out_cx) : sift_col_rel(idx); /* check-memory: allow no lock or catalog read before last use */
		*out_result = (*out_ptr = (void *) r, *out_cx = (void *) r->schema, *out_ptr2 = (void *) r->f1->policy, *out_ptr3 = (void *) &r->f1->pagg, *out_ptr4 = (void *) r->f1->cut, *out_ptr5 = (void *) r->scope_leaf, *out_num = r->f1->ncut, *out_num2 = r->nscope, *out_num3 = r->f1->nconn, *out_flag = sift_col_key_cut(r), *out_flag2 = r->track, (uint64) (uintptr_t) r->scope_cols);
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_relation_info(void *ptr, void *old_rel, int64 *out_num, void **out_ptr2, bool *out_flag, int64 *out_num2, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		SiftColRel *r = sift_col_rel(ptr); /* check-memory: allow no lock or catalog read before last use */
		int			cl = sift_col_int_cut_leaf(r);
		*out_num = cl;
		if (cl >= 0) {
			const SiftColDef *d = &r->schema->cols[cl];
			*out_ptr2 = (void *) d, *out_flag = r->name[d->attno], *out_num2 = sift_col_index_attno_in(ptr, d->attno, old_rel);
		}
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_track_info(void *ptr, void *heap, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		Relation	idx = ptr;
		SiftColRel *r = sift_col_rel(idx); /* check-memory: allow no lock or catalog read before last use */
		*out_result = !r->rowkey || (sift_col_row_key_notnull(heap, idx->rd_index->indkey.values[r->rowkey_attno - 1]) && OidIsValid(sift_col_row_key_unique(heap, idx->rd_index->indkey.values[r->rowkey_attno - 1])));
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_col_ric_origin(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_col_ric_origin(ptr)); }
SiftStatus sift_pg_f1_quote_literal_cstr(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) quote_literal_cstr(sift_col_options_row_key(ptr))); }
SiftStatus sift_pg_f1_list_free_deep(void *trigs, SiftErrBuf *err) { CF_TRY(err, list_free_deep(trigs)); }
SiftStatus sift_pg_f1_col_track_made_before(void *snap, bool own, uint64 indexoid, uint64 base_xid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ((Snapshot) snap)->snapshot_type == SNAPSHOT_MVCC && (own ? sift_col_track_made_before((Oid) indexoid, snap) : !XidInMVCCSnapshot((TransactionId) base_xid, snap))); }
SiftStatus sift_pg_f1_slot_getsomeattrs(void *slot, int64 upto, int64 cut_att, void *cut_def, bool cut_name, bool *out_flag, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = slot;
	bool		nl = false;
	Datum		key;
	SiftColValue v;
	slot_getsomeattrs(sl, Max((AttrNumber) upto, (AttrNumber) cut_att));
	key = slot_getattr(sl, (AttrNumber) cut_att, &nl);
	*out_flag = nl;
	if (!nl)
	sift_col_datum_values(cut_def, key, cut_name, &v), *out_num = v.v.i);
}
SiftStatus sift_pg_f1_col_key_range_by(int64 num, bool has_val, bool has_null, int64 lo, int64 hi, void *ptr, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, DvRouteArg	ra = {(int) num, has_val, has_null, lo, hi};
	SiftKeyRange rng;
	*out_result = (void *) (ra.cut_leaf >= 0 && sift_col_key_range_by(ptr, dv_noted_keys, &ra, &rng) ? sift_dir_read_range(ptr, &rng) : sift_dir_read(ptr)));
}
SiftStatus sift_pg_f1_maint_memory_context_switch_to(void *mcxt, void *keys, uint64 value, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(mcxt);
	void	   *res = sift_addr_idx_make(keys, (uint32) value);
	MemoryContextSwitchTo(old);
	*out_result = (void *) res);
}
SiftStatus sift_pg_f1_track_hash(uint64 idx, uint64 *out_result, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) { CF_TRY(err, *out_result = (sift_xact_touch(), (*out_value = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid) idx)), *out_value2 = GetSysCacheHashValue1(INDEXRELID, ObjectIdGetDatum((Oid) idx)), sift_col_track_index_live((Oid) idx)))); }
SiftStatus sift_pg_f1_col_track_index_live(uint64 indexoid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_track_index_live((Oid) indexoid)); }
SiftStatus sift_pg_f1_item_pointer_set(void *ptr, void *tg_rel, bool hot, uint64 blk, uint64 off, bool trig_is_heap_only, void *tg_tuple, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		Relation	idx = ptr, tg = tg_rel;
		if (!hot) {
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) blk, (OffsetNumber) off);
			if (trig_is_heap_only
#ifdef SIFT_TESTING
			&& !sift_test_no_chain_root
#endif
			)
			ItemPointerSetOffsetNumber(&tid, sift_chain_root(&r3_rowmemo_hot, tg, &tid));
			sift_col_tomb_hold_tid(idx, &tid);
		}
		*out_result = ((!hot || RelationGetIndexPredicate(idx) == NIL) && sift_conn_journal_on(idx)) ? (sift_conn_ended_row(idx, tg, tg_tuple, hot), 0) : 0;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_col_row_key_attno(void *ptr, void *ptr2, void *old_rel, void *updatedcols, bool fired_by_update, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr, heap = ptr2, oldr = old_rel;
	const Bitmapset *upd = updatedcols;
	AttrNumber	oatt = sift_col_row_key_attno(idx, oldr);
	*out_result = fired_by_update && upd != NULL && !bms_is_member(oatt - FirstLowInvalidHeapAttributeNumber, upd) && (heap->trigdesc == NULL || !heap->trigdesc->trig_update_before_row) && RelationGetIndexPredicate(idx) == NIL && sift_col_updates_supersede() && !r3_update_may_move_rows(oldr, upd));
}
SiftStatus sift_pg_f1_col_track_old_keys(void *ptr, void *heap, void *old_rel, void *old_rows, bool tombstone, SiftErrBuf *err) { CF_TRY(err, sift_col_track_old_keys(ptr, heap, old_rel, old_rows, tombstone)); }
SiftStatus sift_pg_f1_check_for_interrupts(void *ptr, int64 num, uint64 value, void *offs, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation	heap = ptr;
	Buffer		vmbuf = (Buffer) *out_num;
	BlockNumber blk = (BlockNumber) value;
	OffsetNumber *out = offs;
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
	*out_result = (*out_num = vmbuf, (uint64) nout));
}
SiftStatus sift_pg_f1_maint_relation_get_index_list(bool flag, void *heap, uint64 relid, void *tbls, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, List	   *l = flag ? RelationGetIndexList((Relation) heap) : find_all_inheritors((Oid) relid, NoLock, NULL);
	Oid		   *out = tbls;
	int			n = 0;
	foreach_oid(oid, l)
	if (n < (int) num)
	out[n++] = oid;
	*out_result = (uint64) n);
}
SiftStatus sift_pg_f1_rowmemo_reset(SiftErrBuf *err) { CF_TRY(err, sift_xact_touch(), sift_xact_callback(r3_rowmemo_reset, NULL), sift_syscache_register(RELOID, r3_rowmemo_inval, (Datum) 0), sift_syscache_register(INDEXRELID, r3_rowmemo_inval, (Datum) 0)); }
SiftStatus sift_pg_f1_object_address_set(uint64 trigger, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress obj;
	ObjectAddressSet(obj, TriggerRelationId, (Oid) trigger);
	sift_drop_object(&obj));
}
SiftStatus sift_pg_f1_phase_visit(bool concurrent, uint64 heapoid, SiftErrBuf *err) {
	CF_TRY(err, sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count));
	sift_drop_stats.events++;
	if (!concurrent)
	sift_keystore_note_drop((Oid) heapoid);
	else {
		sift_drop_stats.deferred++;
		sift_xact_keep_for_statement(r3_gone_xact_cb);
	});
}
SiftStatus sift_pg_f1_search_sys_cache_exists1(uint64 oid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) oid))); }
SiftStatus sift_pg_f1_note_drop(uint64 heapoid, SiftErrBuf *err) { CF_TRY(err, sift_xact_touch(), sift_keystore_note_drop((Oid) heapoid)); }
SiftStatus sift_pg_f1_keystore_finish_drops(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_keystore_finish_drops()); }
SiftStatus sift_pg_f1_xact_callback(uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, sift_xact_callback(r3_gone_xact_cb, NULL);
	*out_result = (IsTransactionState()) ? (*out_num = (int64) GetCurrentStatementStartTimestamp(), sift_xact_keep_for_statement(r3_gone_xact_cb), 1) : (*out_num = 0, 0));
}
SiftStatus sift_pg_f1_worker_register(uint64 xid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum((TransactionId) xid))); }
SiftStatus sift_pg_f1_worker_nap(int64 nap_ms, SiftErrBuf *err) { CF_TRY(err, sift_worker_nap((int) nap_ms)); }
SiftStatus sift_pg_f1_shm_register_before_exit(SiftErrBuf *err) { CF_TRY(err, sift_shm_register_before_exit(r3_orphan_worker_exit, (Datum) 0)); }
SiftStatus sift_pg_f1_shm_wake(int64 wake_procno, SiftErrBuf *err) { CF_TRY(err, sift_shm_wake((int) wake_procno)); }
SiftStatus sift_pg_f1_xact_lock_table_wait(uint64 value, SiftErrBuf *err) { CF_TRY(err, XactLockTableWait((TransactionId) value, NULL, NULL, XLTW_None)); }
SiftStatus sift_pg_f1_reset_latch(SiftErrBuf *err) {
	CF_TRY(err, ResetLatch(MyLatch);
	CHECK_FOR_INTERRUPTS());
}
SiftStatus sift_pg_f1_drop_worker_drop_one_inner(uint64 trig_oid, uint64 relid, uint64 funcoid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = r3_drop_worker_drop_one_inner((Oid) trig_oid, (Oid) relid, (Oid) funcoid)); }
SiftStatus sift_pg_f1_host_oid_scan_begin(uint64 value, uint64 heapoid_filter, bool flag, void *wcx, uint64 *out_result, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, Oid			funcoid = (Oid) value, hf = (Oid) heapoid_filter;
	Relation	trel;
	SysScanDesc sc = OidIsValid(hf) ? sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, hf, &trel) : (trel = table_open(TriggerRelationId, AccessShareLock), systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL));
	HeapTuple	tp;
	List	   *l = NIL;
	while (HeapTupleIsValid(tp = systable_getnext(sc))) {
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
		if (tg->tgfoid == funcoid && (!flag || !OidIsValid(sift_col_track_trigger_index(tg->oid)))) {
			TrackTriggerC *t = palloc(sizeof(TrackTriggerC));
			*t = (TrackTriggerC){tg->oid, tg->tgrelid};
			l = lappend(l, t);
		}
	}
	systable_endscan(sc), table_close(trel, AccessShareLock);
	{
		int			n = list_length(l), i = 0;
		TrackTriggerC *arr = n > 0 ? MemoryContextAlloc(wcx ? (MemoryContext) wcx : CurrentMemoryContext, (size_t) n * sizeof(TrackTriggerC)) : NULL;
		foreach_ptr(TrackTriggerC, t, l)
		arr[i++] = *t;
		{ *out_result = (*out_ptr = arr, (uint64) n); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_undepend(uint64 value, uint64 idx, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress trig, idxa;
	sift_undepend(TriggerRelationId, (Oid) value, DEPENDENCY_AUTO, RelationRelationId, (Oid) idx);
	ObjectAddressSet(trig, TriggerRelationId, (Oid) value);
	ObjectAddressSet(idxa, RelationRelationId, (Oid) idx);
	sift_depend(&idxa, &trig, DEPENDENCY_NORMAL));
}
SiftStatus sift_pg_f1_superuser(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = superuser()); }
SiftStatus sift_pg_f1_report(int64 elevel, int64 num, void *msg, void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, ereport((int) elevel, (errcode((int) num), errmsg("%s", (const char *) msg), ptr ? errdetail("%s", (const char *) ptr) : 0, ptr2 ? errhint("%s", (const char *) ptr2) : 0))); }
SiftStatus sift_pg_f1_report_invariant(uint64 value, SiftErrBuf *err) { CF_TRY(err, SIFT_INVARIANT(false, "segment %llu left the directory while its partitions were recorded", (unsigned long long) value)); }
void sift_pg_f1_recovery_in_progress(uint64 *out_result) { *out_result = RecoveryInProgress(); }
void sift_pg_f1_relam(void *rel, uint64 *out_result) { *out_result = ((Relation) rel)->rd_rel->relam == HEAP_TABLE_AM_OID; }
void sift_pg_f1_relpersistence(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_rel->relpersistence == RELPERSISTENCE_TEMP; }
void sift_pg_f1_indisvalid(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_index->indisvalid; }
void sift_pg_f1_index_ready(void *ptr, uint64 *out_result) { *out_result = sift_index_ready((Relation) ptr); }
void sift_pg_f1_trk_naptime_ms(uint64 *out_result) { *out_result = (uint64) (int64) sift_maintenance_naptime; }
void sift_pg_f1_is_parallel_worker(void *ptr, uint64 *out_result) { *out_result = (sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && ((Relation) ptr)->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(ptr)); }
void sift_pg_f1_transaction_id_is_current_transaction_id(uint64 xid, uint64 *out_result) { *out_result = TransactionIdIsCurrentTransactionId((TransactionId) xid); }
void sift_pg_f1_catmemo_begin(uint64 *out_result) { *out_result = sift_catmemo_begin(&track_memo_ring); }
void sift_pg_f1_catmemo_valid(uint64 memo_gen, uint64 *out_result) { *out_result = sift_catmemo_valid(&track_memo_ring, memo_gen); }
void sift_pg_f1_catmemo_slot(uint64 *out_result) { *out_result = (uint64) SIFT_CATMEMO_SLOT(track_memo_ring, 8); }
void sift_pg_f1_quarantine_skips(void *ptr, uint64 *out_result) { *out_result = sift_quarantine_skips((Relation) ptr, SIFT_SKIP_WRITE); }
void sift_pg_f1_get_top_transaction_id_if_any(uint64 *out_result) { *out_result = GetTopTransactionIdIfAny(); }
void sift_pg_f1_get_current_statement_start_timestamp(uint64 *out_result) { *out_result = (uint64) GetCurrentStatementStartTimestamp(); }
void sift_pg_f1_xact_is_pre_end(int64 event, uint64 *out_result) { *out_result = sift_xact_is_pre_end((XactEvent) event); }
void sift_pg_f1_orphan_shm_get(void **out_result) { *out_result = (void *) orphan_shm_get(); }
void sift_pg_f1_spin_acquire(void *lock) { SpinLockAcquire((slock_t *) lock); }
void sift_pg_f1_spin_release(void *lock) { SpinLockRelease((slock_t *) lock); }
void sift_pg_f1_worker_env(uint64 *out_result, int64 *out_num, int64 *out_num2, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4) { *out_result = (*out_num = MyProcPid, *out_num2 = MyProcNumber, *out_flag = IsUnderPostmaster, *out_flag2 = IsParallelWorker(), *out_flag3 = sift_async_maintenance, *out_flag4 = IsInParallelMode(), MyDatabaseId); }
void sift_pg_f1_worker_slot(bool flag, int64 idx) {
	{
		r3_orphan_worker_owns_slot = flag;
		r3_my_slot_idx = (int) idx;
	}
}
void sift_pg_f1_worker_context(void *cur_cx) {
	r3_worker_cx = cur_cx;
}
void sift_pg_f1_worker_cleanup(void **out_result) {
	r3_orphan_worker_exit(0, (Datum) 0);
	*out_result = (void *) r3_worker_cx;
}
void sift_pg_f1_index_state(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, void **out_ptr2) {
	Relation	idx = ptr;
	*out_flag = sift_col_is_index(idx) && sift_maint_worker_options(idx) && !sift_index_quarantined(idx) && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
	*out_flag2 = idx->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(idx) && !sift_index_quarantined(idx) && sift_col_format_major(idx) == SIFT_FORMAT_MAJOR && sift_col_track_on(idx);
	*out_result = (*out_ptr2 = (void *) RelationGetRelationName(idx), idx->rd_rel->relkind);
}
void sift_pg_f1_maintenance_settings(void *ptr, int64 num5, int64 num6, uint64 *out_result, uint64 *out_value, uint64 *out_value2, uint64 *out_value3, int64 *out_num, int64 *out_num2, int64 *out_num3, int64 *out_num4, bool *out_flag, bool *out_flag2) {
	Relation	idx = ptr;
	*out_value = sift_vacuum_rewrite_cap(), *out_value2 = sift_limit(merge_fanin, MERGE_MAX_FANIN);
	*out_value3 = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
	*out_result = (*out_num = sift_vacuum_rewrite_limit, *out_num2 = max_wal_size_mb, *out_num3 = max_parallel_maintenance_workers, *out_num4 = idx ? sift_col_options(idx)->dead_rewrite_pct : 0, *out_flag = idx ? sift_col_is_index(idx) : false, *out_flag2 = idx && *out_flag ? sift_col_key_cut(sift_col_rel(idx)) : false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, num5 > 0 ? (int) num5 : 1, num6 > 0 ? (int) num6 : 1));
}
void sift_pg_f1_dvecs(void *log, void *ch, uint64 *out_result, void **out_ch, uint64 *out_value, uint64 *out_value2, uint64 *out_value3, bool *out_flag) {
	*out_ch = ch;
	SiftTombLog *l = log;
	*out_result = (*(SiftTombChan *) *out_ch = l->chan, *out_value = l->gen, *out_value2 = l->foldable, *out_value3 = l->foldable_dv, *out_flag = l->fold_due, l->dvecs);
}
void sift_pg_f1_fold_due(void *log_p, uint64 value, uint64 value2, bool due) {
	((SiftTombLog *) log_p)->foldable = value;
	((SiftTombLog *) log_p)->foldable_dv = value2;
	((SiftTombLog *) log_p)->fold_due = due;
}
void sift_pg_f1_maint_atttypid(void *ptr, uint64 *out_result) {
	Relation	idx = ptr;
	for (int i = 0; i < RelationGetDescr(idx)->natts; i++)
	if (TupleDescAttr(RelationGetDescr(idx), i)->atttypid == JSONBOID)
	{ *out_result = 1; goto done; }
	*out_result = 0;
	done: ;
}
void sift_pg_f1_isnull(void *ptr) {
	((FunctionCallInfo) ptr)->isnull = true;
}
void sift_pg_f1_rows_test_no_track(uint64 *out_result, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4) {
#ifdef SIFT_TESTING
	*out_flag = sift_test_no_track, *out_flag2 = sift_test_no_supersede, *out_flag3 = sift_test_col_record_partitions, *out_flag4 = sift_test_col_net;
#else
	*out_flag = *out_flag2 = false, *out_flag3 = *out_flag4 = true;
#endif
	*out_result = 0;
}
void sift_pg_f1_maint_requested_at(void *snap, uint64 *out_result, uint64 *out_value, uint64 *out_value2, int64 *out_num, int64 *out_num2) {
	const SiftMetaPageData *m = snap;
	*out_result = (*out_value = m->high_water, *out_value2 = m->shrink_blocked, *out_num = m->last_shrink, *out_num2 = m->maint_requested_at, 0);
}
void sift_pg_f1_parent(void *m2, void *m1) {
	((SiftMemTracker *) m2)->parent = m1;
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
