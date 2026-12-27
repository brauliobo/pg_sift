#include "postgres.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/api/rel.h"
#include "col/f1/am.h"
#include "col/f1/src_wide.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/f1/lane.h"
#include "core/f1/store/int.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/maint.h"
#include "core/maint/vacuum.h"
#include "core/parbuild.h"
#include "core/reads.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xlog.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/cost.h"
#include "table/f1/reader.h"
#include "table/f1/scan_int.h"


extern SiftStatus sift_table_pg_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		LockPage(in_relation, in_block, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_unlock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_unlock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		UnlockPage(in_relation, in_block, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_try_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode,
                                              bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_try_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, bool *out_value,
                            SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = ConditionalLockPage(in_relation, in_block, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_lock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_lock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		LockTuple(in_relation, in_tid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_unlock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_unlock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		UnlockTuple(in_relation, in_tid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_wait_xact(Relation in_relation, ItemPointer in_tid, TransactionId in_xid,
                                          XLTW_Oper xltw_oper, SiftErrBuf *err);

SiftStatus
sift_table_pg_wait_xact(Relation in_relation, ItemPointer in_tid, TransactionId in_xid, XLTW_Oper xltw_oper,
                        SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		XactLockTableWait(in_xid, in_relation, in_tid, xltw_oper);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_try_lock_relation(Oid in_oid, LOCKMODE in_mode, bool *out_value,
                                                  SiftErrBuf *err);

SiftStatus
sift_table_pg_try_lock_relation(Oid in_oid, LOCKMODE in_mode, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = ConditionalLockRelationOid(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_predicate_lock(Relation in_relation, Snapshot in_snapshot, SiftErrBuf *err);

SiftStatus
sift_table_pg_predicate_lock(Relation in_relation, Snapshot in_snapshot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		PredicateLockRelation(in_relation, in_snapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_conflict(Relation in_relation, ItemPointer in_tid, BlockNumber in_block,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_check_conflict(Relation in_relation, ItemPointer in_tid, BlockNumber in_block, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		CheckForSerializableConflictIn(in_relation, in_tid, in_block);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_current_xid(TransactionId *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_current_xid(TransactionId *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = GetCurrentTransactionId();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_oldest_xid(Relation in_relation, TransactionId *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_oldest_xid(Relation in_relation, TransactionId *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = GetOldestNonRemovableTransactionId(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_start_transaction(SiftErrBuf *err);

SiftStatus
sift_table_pg_start_transaction(SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		StartTransactionCommand();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_commit_transaction(SiftErrBuf *err);

SiftStatus
sift_table_pg_commit_transaction(SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		CommitTransactionCommand();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_set_config(const char *in_str, const char *in_str2, SiftErrBuf *err);

SiftStatus
sift_table_pg_set_config(const char *in_str, const char *in_str2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SetConfigOption(in_str, in_str2, PGC_SUSET, PGC_S_OVERRIDE);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_count_insert(Relation in_relation, PgStat_Counter pgstat_counter,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_count_insert(Relation in_relation, PgStat_Counter pgstat_counter, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		pgstat_count_heap_insert(in_relation, pgstat_counter);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_count_delete(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_count_delete(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		pgstat_count_heap_delete(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_count_update(Relation in_relation, bool in_bool, bool in_bool2,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_count_update(Relation in_relation, bool in_bool, bool in_bool2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		pgstat_count_heap_update(in_relation, in_bool != 0, in_bool2 != 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_transaction_snapshot(Snapshot *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_transaction_snapshot(Snapshot *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = GetTransactionSnapshot();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_register_snapshot(Snapshot in_snapshot, Snapshot *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_register_snapshot(Snapshot in_snapshot, Snapshot *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = RegisterSnapshot(in_snapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_unregister_snapshot(Snapshot in_snapshot, SiftErrBuf *err);

SiftStatus
sift_table_pg_unregister_snapshot(Snapshot in_snapshot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		UnregisterSnapshot(in_snapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_cv_init(ConditionVariable *in_condition);

void
sift_table_pg_cv_init(ConditionVariable *in_condition)
{
	ConditionVariableInit(in_condition);
}

extern void sift_table_pg_cv_prepare(ConditionVariable *in_condition);

void
sift_table_pg_cv_prepare(ConditionVariable *in_condition)
{
	ConditionVariablePrepareToSleep(in_condition);
}

extern SiftStatus sift_table_pg_cv_sleep(ConditionVariable *in_condition, uint32 in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_cv_sleep(ConditionVariable *in_condition, uint32 in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ConditionVariableSleep(in_condition, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_cv_cancel(void);

void
sift_table_pg_cv_cancel(void)
{
	ConditionVariableCancelSleep();
}

extern void sift_table_pg_cv_broadcast(ConditionVariable *in_condition);

void
sift_table_pg_cv_broadcast(ConditionVariable *in_condition)
{
	ConditionVariableBroadcast(in_condition);
}

extern SiftStatus sift_table_pg_alloc_context(MemoryContext in_parent, bool in_bool, MemoryContext *out_value,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_alloc_context(MemoryContext in_parent, bool in_bool, MemoryContext *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (in_bool != 0 ? AllocSetContextCreate(in_parent, "sift_table f1", ALLOCSET_DEFAULT_SIZES)
		                           : AllocSetContextCreate(in_parent, "sift_table f1", ALLOCSET_SMALL_SIZES));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_window_context(MemoryContext in_parent, MemoryContext *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_window_context(MemoryContext in_parent, MemoryContext *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_mem_allocset_create(in_parent, "sift_table f1 window");
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_vacuum_delay(SiftErrBuf *err);

SiftStatus
sift_table_pg_vacuum_delay(SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_vacuum_delay_point();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_update_relstats(Relation in_relation, BlockNumber in_block, double in_count,
                                                TransactionId in_xid, MultiXactId multixactid, bool in_bool,
                                                SiftErrBuf *err);

SiftStatus
sift_table_pg_update_relstats(Relation in_relation, BlockNumber in_block, double in_count,
                              TransactionId in_xid, MultiXactId multixactid, bool in_bool, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		bool fz = false, mz = false;
		sift_vac_update_relstats(in_relation, in_block, in_count, 0, 0, in_bool != 0, in_xid, multixactid,
		                         &fz, &mz, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_report_vacuum(Relation in_relation, double in_count, double in_count2,
                                              TimestampTz timestamptz, SiftErrBuf *err);

SiftStatus
sift_table_pg_report_vacuum(Relation in_relation, double in_count, double in_count2, TimestampTz timestamptz,
                            SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_pgstat_report_vacuum(in_relation, in_count, in_count2, timestamptz);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_phase_wait(int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_phase_wait(int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
#ifdef SIFT_TESTING
		sift_test_phase_wait((SiftTestPhase)in_number);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_test_gate(int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_test_gate(int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
#ifdef SIFT_TESTING
		sift_tbl_gate(in_number);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_maintenance_lock(Relation in_relation, bool in_bool, TransactionId in_xid,
                                                 bool *out_ok, uint64 *out_horizon, SiftErrBuf *err);

SiftStatus
sift_table_pg_maintenance_lock(Relation in_relation, bool in_bool, TransactionId in_xid, bool *out_ok,
                               uint64 *out_horizon, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		FullTransactionId h = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), in_xid);
		*out_horizon = U64FromFullTransactionId(h);
		*out_ok = sift_maint_lock(in_relation, in_bool != 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_snapshot_conflict(Relation in_relation, uint64 in_amount, SiftErrBuf *err);

SiftStatus
sift_table_pg_snapshot_conflict(Relation in_relation, uint64 in_amount, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		FullTransactionId h = FullTransactionIdFromU64(in_amount);
		FullTransactionIdRetreat(&h);
		(void)sift_wal_snapshot_conflict(in_relation, InvalidBlockNumber, h);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_cache_context(MemoryContext *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_cache_context(MemoryContext *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_cache_create_context("sift cache table");
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_write(const char *in_str, SiftErrBuf *err);

SiftStatus
sift_table_pg_check_write(const char *in_str, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		PreventCommandIfReadOnly(in_str);
		PreventCommandDuringRecovery(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_acl(Oid in_oid, AclMode in_mask, AclResult *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_check_acl(Oid in_oid, AclMode in_mask, AclResult *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = pg_class_aclcheck(in_oid, GetUserId(), in_mask);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_missing_relation(Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_missing_relation(Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_rel_missing(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_report_message(const char *in_str, const char *in_str2, const char *in_str2b,
                                               int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_report_message(const char *in_str, const char *in_str2, const char *in_str2b, int in_number,
                             SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ereport(in_number, (errmsg("%s", in_str), in_str2 ? errdetail("%s", in_str2) : 0,
		                    in_str2b ? errhint("%s", in_str2b) : 0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_vacuum_costs(void);

void
sift_table_pg_vacuum_costs(void)
{
	VacuumUpdateCosts();
}

extern SiftStatus sift_table_pg_worker_nap(int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_worker_nap(int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_worker_nap(in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_log_maintenance(Relation in_relation, const char *in_str,
                                                TimestampTz timestamptz, int64 in_amount, int64 in_amount2,
                                                SiftErrBuf *err);

SiftStatus
sift_table_pg_log_maintenance(Relation in_relation, const char *in_str, TimestampTz timestamptz,
                              int64 in_amount, int64 in_amount2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_log_maint(in_relation, in_str, timestamptz, in_amount2, in_amount);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_flush_reads(Relation in_relation, SiftMetaPageData *metapagedata,
                                            SiftMetaReads *metareads, SiftErrBuf *err);

SiftStatus
sift_table_pg_flush_reads(Relation in_relation, SiftMetaPageData *metapagedata, SiftMetaReads *metareads,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_scans_note(in_relation, metapagedata);
		sift_reads_flush(in_relation, NULL, NULL, metareads);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_count_scan(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_count_scan(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		pgstat_count_heap_scan(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tuple_stats(Relation in_relation, Oid in_oid, double *out_dead,
                                            double *out_tuples, SiftErrBuf *err);

SiftStatus
sift_table_pg_tuple_stats(Relation in_relation, Oid in_oid, double *out_dead, double *out_tuples,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(in_oid);
		double dead = tab ? Max((double)tab->dead_tuples, 0.0) : 0.0, rt = (in_relation)->rd_rel->reltuples;
		*out_dead = dead;
		*out_tuples = rt;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_vacuum_deferred(uint64 in_amount, int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_vacuum_deferred(uint64 in_amount, int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_vacuum_say_deferred(in_number, in_amount);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_entries(Relation in_relation, const SiftDirSnapshot *siftdirsnapshot,
                                             uint64 *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_entries(Relation in_relation, const SiftDirSnapshot *siftdirsnapshot, uint64 *out_value,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_tomb_entries(in_relation, siftdirsnapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}
