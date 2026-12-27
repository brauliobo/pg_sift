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
#include "agg/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "col/am/ffi.h"
#include "col/f1/store_ops.h"
#include "col/f1/ffi.h"
#include "col/ffi.h"
#include "core/bounds.h"
#include "core/scan_types.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/maint/int.h"
#include "core/shm/ffi.h"
#include "core/ffi.h"
#include "core/test_phase.h"

extern SiftStatus sift_rs_col_stamps_sql(FunctionCallInfo fcinfo, SiftErrBuf *eb);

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
SiftStatus sift_pg_f1_object_address_set(uint64 trigger, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress obj;
	ObjectAddressSet(obj, TriggerRelationId, (Oid) trigger);
	sift_drop_object(&obj));
}
SiftStatus sift_pg_f1_search_sys_cache_exists1(uint64 oid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) oid))); }
SiftStatus sift_pg_f1_note_drop(uint64 heapoid, SiftErrBuf *err) { CF_TRY(err, sift_xact_touch(), sift_keystore_note_drop((Oid) heapoid)); }
SiftStatus sift_pg_f1_keystore_finish_drops(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_keystore_finish_drops()); }
SiftStatus sift_pg_f1_worker_register(uint64 xid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum((TransactionId) xid))); }
SiftStatus sift_pg_f1_worker_nap(int64 nap_ms, SiftErrBuf *err) { CF_TRY(err, sift_worker_nap((int) nap_ms)); }
SiftStatus sift_pg_f1_shm_wake(int64 wake_procno, SiftErrBuf *err) { CF_TRY(err, sift_shm_wake((int) wake_procno)); }
SiftStatus sift_pg_f1_xact_lock_table_wait(uint64 value, SiftErrBuf *err) { CF_TRY(err, XactLockTableWait((TransactionId) value, NULL, NULL, XLTW_None)); }
SiftStatus sift_pg_f1_reset_latch(SiftErrBuf *err) {
	CF_TRY(err, ResetLatch(MyLatch);
	CHECK_FOR_INTERRUPTS());
}
SiftStatus sift_pg_f1_undepend(uint64 value, uint64 idx, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress trig, idxa;
	sift_undepend(TriggerRelationId, (Oid) value, DEPENDENCY_AUTO, RelationRelationId, (Oid) idx);
	ObjectAddressSet(trig, TriggerRelationId, (Oid) value);
	ObjectAddressSet(idxa, RelationRelationId, (Oid) idx);
	sift_depend(&idxa, &trig, DEPENDENCY_NORMAL));
}
SiftStatus sift_pg_f1_superuser(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = superuser()); }
SiftStatus
sift_pg_f1_report(int64 elevel, int64 num, void *msg, void *ptr, void *ptr2, SiftErrBuf *err)
{
	CF_TRY(err, ereport((int) elevel, (errcode((int) num), errmsg("%s", (const char *) msg),
									   ptr ? errdetail("%s", (const char *) ptr) : 0,
									   ptr2 ? errhint("%s", (const char *) ptr2) : 0)));
}
SiftStatus sift_pg_f1_report_invariant(uint64 value, SiftErrBuf *err) { CF_TRY(err, SIFT_INVARIANT(false, "segment %llu left the directory while its partitions were recorded", (unsigned long long) value)); }
void sift_pg_f1_recovery_in_progress(uint64 *out_result) { *out_result = RecoveryInProgress(); }
void sift_pg_f1_relam(void *rel, uint64 *out_result) { *out_result = ((Relation) rel)->rd_rel->relam == HEAP_TABLE_AM_OID; }
void sift_pg_f1_relpersistence(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_rel->relpersistence == RELPERSISTENCE_TEMP; }
void sift_pg_f1_indisvalid(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_index->indisvalid; }
void sift_pg_f1_index_ready(void *ptr, uint64 *out_result) { *out_result = sift_index_ready((Relation) ptr); }
void sift_pg_f1_trk_naptime_ms(uint64 *out_result) { *out_result = (uint64) (int64) sift_maintenance_naptime; }
void
sift_pg_f1_is_parallel_worker(void *ptr, uint64 *out_result)
{
	*out_result = (sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() &&
				   ((Relation) ptr)->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(ptr));
}
void sift_pg_f1_transaction_id_is_current_transaction_id(uint64 xid, uint64 *out_result) { *out_result = TransactionIdIsCurrentTransactionId((TransactionId) xid); }
void sift_pg_f1_quarantine_skips(void *ptr, uint64 *out_result) { *out_result = sift_quarantine_skips((Relation) ptr, SIFT_SKIP_WRITE); }
void sift_pg_f1_get_top_transaction_id_if_any(uint64 *out_result) { *out_result = GetTopTransactionIdIfAny(); }
void sift_pg_f1_get_current_statement_start_timestamp(uint64 *out_result) { *out_result = (uint64) GetCurrentStatementStartTimestamp(); }
void sift_pg_f1_xact_is_pre_end(int64 event, uint64 *out_result) { *out_result = sift_xact_is_pre_end((XactEvent) event); }
void sift_pg_f1_spin_acquire(void *lock) { SpinLockAcquire((slock_t *) lock); }
void sift_pg_f1_spin_release(void *lock) { SpinLockRelease((slock_t *) lock); }
void
sift_pg_f1_worker_env(uint64 *out_result, int64 *out_num, int64 *out_num2, bool *out_flag, bool *out_flag2,
					  bool *out_flag3, bool *out_flag4)
{
	*out_result = (*out_num = MyProcPid, *out_num2 = MyProcNumber, *out_flag = IsUnderPostmaster,
				   *out_flag2 = IsParallelWorker(), *out_flag3 = sift_async_maintenance,
				   *out_flag4 = IsInParallelMode(), MyDatabaseId);
}
void sift_pg_f1_index_state(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, void **out_ptr2) {
	Relation	idx = ptr;
	*out_flag = sift_col_is_index(idx) && sift_maint_worker_options(idx) && !sift_index_quarantined(idx) && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
	*out_flag2 = idx->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(idx) && !sift_index_quarantined(idx) && sift_col_format_major(idx) == SIFT_FORMAT_MAJOR && sift_col_track_on(idx);
	*out_result = (*out_ptr2 = (void *) RelationGetRelationName(idx), idx->rd_rel->relkind);
}
void
sift_pg_f1_maintenance_settings(void *ptr, int64 num5, int64 num6, uint64 *out_result, uint64 *out_value,
								uint64 *out_value2, uint64 *out_value3, int64 *out_num, int64 *out_num2,
								int64 *out_num3, int64 *out_num4, bool *out_flag, bool *out_flag2)
{
	Relation	idx = ptr;
	*out_value = sift_vacuum_rewrite_cap(), *out_value2 = sift_limit(merge_fanin, MERGE_MAX_FANIN);
	*out_value3 = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
	*out_result =
		(*out_num = sift_vacuum_rewrite_limit, *out_num2 = max_wal_size_mb,
		 *out_num3 = max_parallel_maintenance_workers,
		 *out_num4 = idx ? sift_col_options(idx)->dead_rewrite_pct : 0,
		 *out_flag = idx ? sift_col_is_index(idx) : false,
		 *out_flag2 = idx && *out_flag ? sift_col_key_cut(sift_col_rel(idx)) : false,
		 sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, num5 > 0 ? (int) num5 : 1, num6 > 0 ? (int) num6 : 1));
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
	{
		*out_result = 1;
		goto done;
	}
	*out_result = 0;
	done: ;
}
void sift_pg_f1_isnull(void *ptr) {
	((FunctionCallInfo) ptr)->isnull = true;
}
void sift_pg_f1_maint_requested_at(void *snap, uint64 *out_result, uint64 *out_value, uint64 *out_value2, int64 *out_num, int64 *out_num2) {
	const SiftMetaPageData *m = snap;
	*out_result = (*out_value = m->high_water, *out_value2 = m->shrink_blocked, *out_num = m->last_shrink, *out_num2 = m->maint_requested_at, 0);
}
void sift_pg_f1_parent(void *m2, void *m1) {
	((SiftMemTracker *) m2)->parent = m1;
}
bool sift_r3_trk_index_ready(void *index) { return sift_index_ready((Relation) index); }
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
