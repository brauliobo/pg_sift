#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#ifdef __linux__
#include <sched.h>
#endif
#include <signal.h>
#include <sys/resource.h>
#include <unistd.h>
#include "access/heapam.h"
#include "access/multixact.h"
#include "catalog/namespace.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "commands/defrem.h"
#include "commands/extension.h"
#include "commands/vacuum.h"
#include "funcapi.h"
#include "postmaster/autovacuum.h"
#include "postmaster/interrupt.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"
#include "storage/procarray.h"
#include "tcop/utility.h"
#include "utils/guc_tables.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/live/live.h"
#include "core/maint/ffi.h"
#include "core/maint/int.h"
#include "core/pg.h"
#include "core/maint/maint.h"
#include "core/sql/inspect_ops.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"
#include "host_pg/ffi_pg.h"

static inline int
sift_maint_worker_by_pid(const SiftMaintShmem *m, int pid)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].pid == pid)
			return w;
	return -1;
}

typedef struct CWalSenderSample {
	int32		pid;
	bool		is_physical, is_catchup_or_streaming;
	int32		sync_priority;
	uint64		apply_lsn, write_lsn, flush_lsn;
} CWalSenderSample;
#ifdef SIFT_TESTING
extern char *sift_test_maint_crash;
#endif
SiftStatus sift_pg_maint_api_check_desc(void *p_0, void *p_1, int64 i_1, int64 i_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		{
			InitMaterializedSRF(fc, 0);
			sift_api_check_desc(((ReturnSetInfo *) fc->resultinfo)->setDesc, p_1, (int) i_1, (int) i_2);
		}
	);
}
SiftStatus sift_pg_maint_tuplestore_putvalues(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		tuplestore_putvalues(((ReturnSetInfo *) fc->resultinfo)->setResult, ((ReturnSetInfo *) fc->resultinfo)->setDesc, p_1, p_2);
	);
}
SiftStatus sift_pg_maint_api_check_desc_5_2(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		{
			TupleDesc	desc;
			SIFT_INVARIANT(get_call_result_type(fc, NULL, &desc) == TYPEFUNC_COMPOSITE, "%s must return a row", (const char *) p_2);
			sift_api_check_desc(desc, p_1, (int) i_1, (int) i_1);
			(*u_0) = u_1 != 0 ? sift_may_read_stats() : sift_may_inspect_rel((Oid) u_2);
		}
	);
}
SiftStatus sift_pg_maint_api_am_by_oid(int64 *i_1, uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			SiftApiAm	am = 0;
			(*u_0) = (u_1 != 0 || IsTransactionState()) && sift_api_am_by_oid(sift_relid_relam((Oid) u_2), &am);
			(*i_1) = (int) am;
		}
	);
}
SiftStatus sift_pg_maint_result_row(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		(*u_0) = (uint64) sift_result_row(fc, p_1, p_2);
	);
}
SiftStatus sift_pg_maint_cstring_to_text(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) PointerGetDatum(cstring_to_text(p_0))); }
SiftStatus sift_pg_maint_may_inspect_rel(uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (sift_may_inspect_rel((Oid) u_1) && (u_2 == 0 || SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) u_1))))); }
SiftStatus sift_pg_maint_pstrdup(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) pstrdup(p_0)); }
SiftStatus sift_pg_maint_unpack_sql_state(int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) unpack_sql_state((int) i_1)); }
uint64 sift_pg_maint_read_get_current_timestamp(void) { return (uint64) GetCurrentTimestamp(); }
uint64 sift_pg_maint_read_my_database_id(void) { return (uint64) MyDatabaseId; }
uint64 sift_pg_maint_read_my_proc_pid(void) { return (uint64) (int64) MyProcPid; }
uint64 sift_pg_maint_read_my_proc_number(void) { return (uint64) (int64) MyProcNumber; }
uint64 sift_pg_maint_read_my_backend_type(void) { return (uint64) (int64) MyBackendType; }
uint64 sift_pg_maint_read_recovery_in_progress(void) { return (uint64) RecoveryInProgress(); }
uint64 sift_pg_maint_read_is_under_postmaster(void) { return (uint64) IsUnderPostmaster; }
uint64 sift_pg_maint_read_is_in_parallel_mode(void) { return (uint64) IsInParallelMode(); }
uint64 sift_pg_maint_read_is_parallel_worker(void) { return (uint64) IsParallelWorker(); }
uint64 sift_pg_maint_read_am_auto_vacuum_worker_process(void) { return (uint64) AmAutoVacuumWorkerProcess(); }
uint64 sift_pg_maint_read_active_snapshot_set(void) { return (uint64) ActiveSnapshotSet(); }
uint64 sift_pg_maint_read_max_worker_processes(void) { return (uint64) (int64) max_worker_processes; }
uint64 sift_pg_maint_read_max_wal_senders(void) { return (uint64) (int64) max_wal_senders; }
uint64 sift_pg_maint_read_sync_rep_requested(void) { return (uint64) SyncRepRequested(); }
uint64 sift_pg_maint_read_xlog_standby_info_active(void) { return (uint64) XLogStandbyInfoActive(); }
uint64 sift_pg_maint_read_pg_wal_usage(void) { return (uint64) pgWalUsage.wal_bytes; }
uint64 sift_pg_maint_read_uintptr_t(void) { return (uint64) (uintptr_t) DataDir; }
uint64 sift_pg_maint_read_config_reload_pending(void) { return (uint64) ConfigReloadPending; }
uint64 sift_pg_maint_read_proc_exit_inprogress(void) { return (uint64) proc_exit_inprogress; }
uint64 sift_pg_maint_read_my_beentry(void) { return (uint64) (MyBEEntry != NULL); }
uint64 sift_pg_maint_read_my_proc(void) { return (uint64) (MyProc != NULL); }
uint64 sift_pg_maint_read_max_backends(void) { return (uint64) (int64) MaxBackends; }
uint64 sift_pg_maint_read_get_current_sub_transaction_id(void) { return (uint64) GetCurrentSubTransactionId(); }
uint64 sift_pg_maint_read_get_top_transaction_id_if_any(void) { return (uint64) GetTopTransactionIdIfAny(); }
uint64 sift_pg_maint_read_async_maintenance(void) { return (uint64) sift_async_maintenance; }
uint64 sift_pg_maint_read_maintenance_naptime(void) { return (uint64) (int64) sift_maintenance_naptime; }
uint64 sift_pg_maint_read_maintenance_cost_delay(void) { return (uint64) (int64) sift_maintenance_cost_delay; }
uint64 sift_pg_maint_read_maintenance_wal_rate(void) { return (uint64) (int64) sift_maintenance_wal_rate; }
uint64 sift_pg_maint_read_standby_conflicts(void) { return (uint64) sift_standby_conflicts; }
uint64 sift_pg_maint_read_vacuum_rewrite_limit(void) { return (uint64) (int64) sift_vacuum_rewrite_limit; }
uint64 sift_pg_maint_read_limit_or(void) { return (uint64) sift_limit_or(maint_backoff_ms, 3600000); }
uint64 sift_pg_maint_read_limit(void) { return (uint64) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS); }
uint64 sift_pg_maint_read_uintptr_t_2_8(void) { return ((uint64) (uintptr_t) &sift_maint_server_host); }
uint64 sift_pg_maint_read_pg_cache_line_size(void) { return (uint64) PG_CACHE_LINE_SIZE; }
uint64 sift_pg_maint_read_max_derived_workers(void) { return (uint64) sift_max_derived_workers; }
uint64 sift_pg_maint_read_bgw_extra(void) { return (uint64) (uintptr_t) (MyBgworkerEntry ? MyBgworkerEntry->bgw_extra : NULL); }
uint64 sift_pg_maint_read_blcksz(void) { return (uint64) (BLCKSZ + SizeOfXLogRecord + MaxSizeOfXLogRecordBlockHeader); }
uint64 sift_pg_maint_read_get_xlog_insert_rec_ptr(void) { return (uint64) GetXLogInsertRecPtr(); }
uint64 sift_pg_maint_read_relation_get_relid(const void *p0) { return (uint64) RelationGetRelid((Relation) p0); }
uint64 sift_pg_maint_read_rd_index(const void *p0) { return (uint64) ((Relation) p0)->rd_index->indrelid; }
uint64 sift_pg_maint_read_rd_rel(const void *p0) { return (uint64) ((Relation) p0)->rd_rel->relpersistence; }
uint64 sift_pg_maint_read_relation_get_relation_name(const void *p0) { return (uint64) (uintptr_t) RelationGetRelationName((Relation) p0); }
uint64 sift_pg_maint_read_rd_rel_2_18(const void *p0) { return (uint64) ((Relation) p0)->rd_rel->relam; }
uint64 sift_pg_maint_read_get_top_transaction_id(void) { return (uint64) GetTopTransactionId(); }
uint64 sift_pg_maint_read_get_background_worker_type_by_pid(const void *p0) { return (uint64) (uintptr_t) GetBackgroundWorkerTypeByPid((int) (uintptr_t) p0); }
uint64 sift_pg_maint_read_transaction_id_is_valid(const void *p0) { return (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdIsInProgress((TransactionId) (uintptr_t) p0)); }
uint64 sift_pg_maint_read_transaction_id_is_valid_2_22(const void *p0) { return (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdDidAbort((TransactionId) (uintptr_t) p0)); }
uint64 sift_pg_maint_read_unlock_page(const void *p0, const void *p1) {
	LOCKMODE	lm = (LOCKMODE) (uintptr_t) p1;
	UnlockPage((Relation) p0, SIFT_MAINT_LOCK_BLKNO, lm);
	return 1;
}
uint64 sift_pg_maint_read_relation_needs_wal(const void *p0) {
	Relation	relation = (Relation) p0;
	return (uint64) RelationNeedsWAL(relation);
}
uint64 sift_pg_maint_read_find_option(void) {
	struct config_generic *g = find_option("sift.async_maintenance", false, true, LOG);
	return g != NULL ? (uint64) g->source : (uint64) PGC_S_DEFAULT;
}
uint64 sift_pg_maint_read_instr_time_set_current(void) {
	instr_time	now;
	INSTR_TIME_SET_CURRENT(now);
	return INSTR_TIME_GET_MICROSEC(now);
}
uint64 sift_pg_maint_read_sched_getaffinity(void) {
#ifdef __linux__
	cpu_set_t	allowed;
	if (sched_getaffinity(0, sizeof(allowed), &allowed) == 0)
		return (uint64) CPU_COUNT(&allowed);
#endif
	return (uint64) Max((int) sysconf(_SC_NPROCESSORS_ONLN), 1);
}
uint64 sift_pg_maint_read_sched_setscheduler(void) {
#ifdef SCHED_BATCH
	struct sched_param sp = {0};
	(void) sched_setscheduler(0, SCHED_BATCH, &sp);
#endif
	errno = 0;
	int			prio = getpriority(PRIO_PROCESS, 0);
	(void) setpriority(PRIO_PROCESS, 0, (prio != -1 || errno == 0) ? Min(19, prio + 10) : 10);
	return 1;
}
uint64 sift_pg_maint_read_proc_exit(const void *p0) {
	proc_exit((int) (uintptr_t) p0);
	return 1;
}
uint64 sift_pg_maint_read_reset_latch(void) {
	ResetLatch(MyLatch);
	return 1;
}
uint64 sift_pg_maint_read_kill(const void *p0) {
	(void) kill((pid_t) (uintptr_t) p0, SIGTERM);
	return 1;
}
uint64 sift_pg_maint_read_pgstat_begin_read_activity(const void *p0, const void *p1) {
	const PgBackendStatus *s = &MyBEEntry[(int) (uintptr_t) p0 - MyProcNumber];
	SiftBackendActivity *act = (SiftBackendActivity *) p1;
	int			before, after;
	do {
		pgstat_begin_read_activity(s, before);
		*act = (SiftBackendActivity) {s->st_backendType, s->st_state == STATE_RUNNING, s->st_databaseid, s->st_procpid, s->st_activity_start_timestamp};
		pgstat_end_read_activity(s, after);
	} while (!pgstat_read_activity_complete(before, after));
	return act->pid > 0;
}
uint64 sift_pg_maint_read_spin_lock_acquire(const void *p0, const void *p1) {
	WalSnd	   *w = &WalSndCtl->walsnds[(int) (uintptr_t) p0];
	SpinLockAcquire(&w->mutex);
	*(CWalSenderSample *) p1 = (CWalSenderSample){.pid = w->pid,
												  .is_physical = w->kind == REPLICATION_KIND_PHYSICAL,
												  .is_catchup_or_streaming = w->state == WALSNDSTATE_CATCHUP ||
																			 w->state == WALSNDSTATE_STREAMING,
												  .sync_priority = w->sync_standby_priority,
												  .apply_lsn = w->apply,
												  .write_lsn = w->write,
												  .flush_lsn = w->flush};
	SpinLockRelease(&w->mutex);
	return 1;
}
uint64 sift_pg_maint_read_oid_is_valid(const void *p0, const void *p1) {
	LOCKTAG		tag;
	uint32		hc;
	int			part;
	LWLock	   *plock;
	dlist_iter	it;
	bool		waiting = false;
	if (!OidIsValid((Oid) (uintptr_t) p1) || MyProc == NULL)
		return 0;
	SET_LOCKTAG_RELATION(tag, (Oid) (uintptr_t) p0, (Oid) (uintptr_t) p1);
	hc = LockTagHashCode(&tag);
	part = LockHashPartition(hc);
	plock = LockHashPartitionLock(hc);
	LWLockAcquire(plock, LW_SHARED);
	dlist_foreach(it, &MyProc->myProcLocks[part]) {
		PROCLOCK   *pl = dlist_container(PROCLOCK, procLink, it.cur);
		LOCK	   *lk = pl->tag.myLock;
		if (lk->tag.locktag_type == LOCKTAG_RELATION && lk->tag.locktag_field1 == tag.locktag_field1 && lk->tag.locktag_field2 == tag.locktag_field2) {
			if (lk->waitMask != 0) {
				LockMethod	mt = GetLocksMethodTable(lk);
				for (LOCKMODE md = 1; md <= mt->numLockModes; md++)
					if ((pl->holdMask & LOCKBIT_ON(md)) != 0 && (mt->conflictTab[md] & lk->waitMask) != 0) {
						waiting = true;
						break;
					}
			}
			break;
		}
	}
	LWLockRelease(plock);
	return waiting;
}
uint64 sift_pg_maint_read_pg_nargs(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	FunctionCallInfo fcinfo = (FunctionCallInfo) p0;
	memcpy(o, (uint64[4]) {PG_NARGS(), PG_NARGS() > 0 ? PG_ARGISNULL(0) : 1, PG_NARGS() > 0 && !PG_ARGISNULL(0) ? PG_GETARG_OID(0) : 0, PG_NARGS() > 1 && !PG_ARGISNULL(1) ? PG_GETARG_BOOL(1) : 0}, 32);
	return 1;
}
uint64 sift_pg_maint_read_sqlerrcode(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {(uint32) ((const ErrorData *) p0)->sqlerrcode, (uintptr_t) ((const ErrorData *) p0)->message, (uintptr_t) ((const ErrorData *) p0)->detail}, 24);
	return 1;
}
uint64 sift_pg_maint_read_strstr(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	    uint64 *o = (uint64 *) p1;
		memcpy(o,
			   (uint64[6]){(uint64) (int64) sift_test_room_segments, sift_test_cut_with_standby,
						   (uintptr_t) sift_test_maint_crash, (uintptr_t) &sift_maint_wait_max_us,
						   sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "bm25_short_dead") != NULL,
						   (uintptr_t) (p0 ? &((SiftMaintShmem *) p0)->test_watch : NULL)},
			   48);
#endif
	return 1;
}
uint64 sift_pg_maint_read_resource_id(const void *p0) {
#ifdef SIFT_TESTING
	static const SiftResourceId ids[6] = {
		sift_resource_id(core_maint_inspect, rel_obs_find_locked_visits, count),
		sift_resource_id(core_maint_inspect, maint_obs_read_visits, count),
		sift_resource_id(core_maint_inspect, rel_observability_visits, count),
		sift_resource_id(core_maint_inspect, maint_history_visits, count),
		sift_resource_id(core_maint_inspect, history_rebuild_reasons_visits, count),
		sift_resource_id(core_maint_inspect, history_fill_progress_visits, count),
	};
	int			w = (int) (uintptr_t) p0;
	sift_phase_visit(ids[w >= 0 && w < 6 ? w : 5]);
#endif
	return 1;
}
uint64 sift_pg_maint_read_uintptr_t_4_0(void) {
	return (uintptr_t) CurrentMemoryContext;
}
uint64 sift_pg_maint_read_uintptr_t_4_1(void) {
	return (uintptr_t) CurrentResourceOwner;
}
uint64 sift_pg_maint_read_shm_lock(const void *p0) {
	return (sift_shm_lock(&((SiftMaintShmem *) p0)->lock), 1);
}
uint64 sift_pg_maint_read_shm_lock_shared(const void *p0) {
	return (sift_shm_lock_shared(&((SiftMaintShmem *) p0)->lock), 1);
}
uint64 sift_pg_maint_read_shm_unlock(const void *p0) {
	return (sift_shm_unlock(&((SiftMaintShmem *) p0)->lock), 1);
}
uint64 sift_pg_maint_read_shm_my_procno(void) {
	return (uint64) sift_shm_my_procno();
}
uint64 sift_pg_maint_read_maint_options(const void *p0) {
	return (uintptr_t) sift_maint_options((Relation) p0);
}
uint64 sift_pg_maint_read_u64set_probe(const void *p0, const void *p1) {
	bool		found = false;
	(void) sift_u64set_probe(p0, (uint64) (uintptr_t) p1, &found);
	return found;
}
uint64 sift_pg_maint_read_test_watch(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				const SiftMaintSlot *sl = p1;
				if (sl->db == m->test_watch.db && sl->rel == m->test_watch.rel && (m->test_watch.kind == SIFT_MK_N || sl->kind == m->test_watch.kind)) {
					m->test_watch.enqueued++;
				}
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_maint_test_watch_attempt(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				const SiftMaintSlot *sl = p1;
				if (sl->db == m->test_watch.db && sl->rel == m->test_watch.rel && (m->test_watch.kind == SIFT_MK_N || sl->kind == m->test_watch.kind)) {
					sift_maint_test_watch_attempt(&m->test_watch, sl->part_id);
				}
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_maint_worker_by_pid(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
    uint64 *o = (uint64 *) p1;
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				int			sw = sift_maint_worker_by_pid(m, (int) (int64) o[0]);
				const int  *wakes = (const int *) (uintptr_t) o[1];
				if (sw >= 0)
					for (int k = 0; k < (int) (int64) o[2]; k++)
						pg_atomic_fetch_add_u64(wakes[k] == m->worker[sw].procno ? &m->test_watch.self_wakes : &m->test_watch.peer_wakes, 1);
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_pg_atomic_fetch_add_u64(const void *p0) {
#ifdef SIFT_TESTING
	pg_atomic_fetch_add_u64(&((SiftMaintShmem *) p0)->test_watch.idle_rounds, 1);
#endif
	return 1;
}
uint64 sift_pg_maint_read_merge_locked(const void *p0) {
	return (((const SiftMaintOps *) p0)->merge_locked != NULL);
}
uint64 sift_pg_maint_read_isnull(const void *p0) {
	((FunctionCallInfo) p0)->isnull = true;
	return 1;
}
uint64 sift_pg_maint_read_pid(const void *p0) {
	return (((const WalSnd *) p0)->pid != 0 && ((const WalSnd *) p0)->kind == REPLICATION_KIND_PHYSICAL && (((const WalSnd *) p0)->state == WALSNDSTATE_CATCHUP || ((const WalSnd *) p0)->state == WALSNDSTATE_STREAMING));
}
uint64 sift_pg_maint_read_tranche_new(const void *p0) {
	return (uint64) (int64) sift_tranche_new((const char *) p0);
}
uint64 sift_pg_maint_read_tranche_register(const void *p0, const void *p1) {
	sift_tranche_register((int) (int64) (uintptr_t) p0, (const char *) p1);
	return 1;
}
