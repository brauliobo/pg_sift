/*
 * host_pg/plan_maint_pg_workers.c - Thin PG C-API leaf primitives, required PG globals,
 * SQL/BGWorker entrypoints, and callback/PG_TRY trampolines for maintenance Rust modules (`maint_pg_ffi`).
 */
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
#include "core/build_guard.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/derived.h"
#include "core/dispatch.h"
#include "core/f1/live/live.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/options.h"
#include "core/u64set.h"
#include "core/maint/rescan_start.h"
#include "core/maint/sched_pick.h"
#include "core/maint/vacuum.h"
#include "core/part_lock.h"
#include "core/progress_internal.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/api.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "core/waits.h"
#include "core/wal_conflict.h"
#include "host_pg/ffi_pg.h"

#define MAINT_MAGIC 0x53464D51

typedef struct SiftPmLeafArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftPmLeafArgs;

typedef struct CWalSenderSample {
	int32		pid;
	bool		is_physical, is_catchup_or_streaming;
	int32		sync_priority;
	uint64		apply_lsn, write_lsn, flush_lsn;
} CWalSenderSample;

typedef struct BulkDeleteCtx {
	const SiftMaintOps *ops;
	IndexVacuumInfo *info;
	IndexBulkDeleteResult *stats;
	IndexBulkDeleteCallback callback;
	void	   *callback_state;
	ResourceOwner caller;
} BulkDeleteCtx;

/* ---- Required PG globals ---- */
BufferAccessStrategy sift_maint_ring;
uint32		sift_pacer_fg_ops = 15;
int			sift_max_derived_workers = 1;
#ifdef SIFT_TESTING
int			sift_test_merge_max_kb = 0;
int			sift_test_room_segments = 0;
bool		sift_test_no_heap_positions = false;
int64		sift_maint_wait_max_us = 0;
bool		sift_test_cut_with_standby = false;
extern char *sift_test_maint_crash;
char	   *sift_test_maint_crash = "";
extern void sift_test_maint_snapshot_gate(SiftMaintKind kind);
#endif
static ProcessUtility_hook_type prev_utility;
static volatile sig_atomic_t worker_terminated;
static int	worker_connect_sqlstate;
static LOCKTAG stay_held;

/* ---- Rust entrypoints called by C trampolines ---- */
extern SiftStatus sift_maint_leaf_op(uint32 op, SiftPmLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_maint_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_maint_shmem_ptrs(SiftMaintShmem *m, void **ptrs);
extern Datum sift_rs_maint_sql(FunctionCallInfo fcinfo, int32 which);
extern void sift_rs_maint_sched_worker_main(Oid db);
extern void sift_rs_maint_sched_launcher_main(void);
extern void sift_rs_maint_startup_rescan_main(void);
extern void sift_rs_maint_switch_segments_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, void *arg);
extern void sift_rs_maint_bulkdelete_cb(void *arg);
extern void sift_rs_maint_vaccleanup_cb(void *arg);
extern void sift_rs_maint_vaccleanup_body_cb(void *arg);
extern void sift_rs_maint_owed_space_cb(void *arg);
extern void sift_rs_maint_owed_xact_cb(int event);
extern void sift_rs_maint_pacer_tel_init_cb(void *ptr);
extern void sift_rs_maint_table_init_cb(void *ptr);
extern void sift_rs_maint_helper_exit_cb(void);
extern void sift_rs_maint_worker_exit_cb(int code, bool term, int conn_sqlstate);
extern void sift_rs_maint_launcher_exit_cb(void);
extern void sift_rs_maint_rel_hold_xact_cb(int kind, SubTransactionId my_sub, SubTransactionId parent_sub);
extern void sift_rs_maint_drain_exit_cb(void);
extern void sift_rs_maint_drain_utility_cb(void *uargs);
extern bool sift_rs_maint_host_spawn(Oid db, SiftMaintTicket t);
extern bool sift_rs_maint_host_should_yield(SiftPacerTier tier, TimestampTz now);
extern void sift_rs_maint_host_pace(SiftPacerTier tier);
extern int	sift_rs_maint_server_effective_max(SiftMaintShmem *m);
extern SiftMaintStep sift_rs_maint_paced_step(const SiftMaintClaim *claim, void *arg);
extern void sift_rs_maint_run_catch_cb(void *m, const ErrorData *err);
extern void sift_rs_maint_online_fallback_body(const SiftMaintOps *ops, Relation index, int elevel);
extern void sift_rs_maint_rel_vac_wait_body(SiftMaintShmem *m, Oid relid);

/* ---- SiftMaintShmem size/init & unified 80-slot pointer extractor ---- */
Size sift_maint_shmem_size(void) {
	return sizeof(SiftMaintShmem);
}
void sift_maint_shmem_init(SiftMaintShmem *m, int tranche_id, uint32 max_workers, uint32 naptime_ms) {
	memset(m, 0, sizeof(*m));
	sift_horizon_ring_init(&m->horizon);
	sift_shm_lock_init(&m->lock, tranche_id);
	pg_atomic_init_u32(&m->max_workers, Min(max_workers, (uint32) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS)));
	sift_maint_rss_init(m);
	memset(m->hash_idx, 0xFF, sizeof(m->hash_idx));
	memset(m->free_bits, 0xFF, sizeof(m->free_bits));
	sift_maint_idx_init(m);
	m->naptime_ms = naptime_ms;
	m->tranche = tranche_id;
	m->magic = MAINT_MAGIC;
}
void sift_maint_shmem_ptrs(SiftMaintShmem *m, void **p) {
	void	   *t[87] = {
		m, &m->incompatible, &m->seq, &m->active_workers, &m->max_workers, &m->launcher,
		&m->naptime_ms, &m->nqueued, &m->nclaimed, &m->claim_seq, &m->spawn_seq, &m->next_gen,
		&m->req_seq, &m->stats, m->worker, m->khash, m->slot, m->slot_seq,
		m->prepared_xid, m->cursor, m->part_key, m->unsettled_horizon, m->first_due, m->tally,
		m->hash_idx, m->free_bits, m->queued, m->claimed, m->live, m->recent,
		m->queued_tier, &m->npart_queued, &m->nqueued_building_fast, &m->rescan_needed, &m->tail_deferred, m->dbstate,
		&m->nrefused, m->refused, &m->ndelay, &m->db_dir_overflow, &m->dbstate_active, m->rel_head,
		m->db_dir, m->db_dir_hash, m->db_dir_free, m->dbstate_hash, m->rel_holds, &m->rel_holds_active,
		m->job_errs, &m->job_errs_next, m->evict_heap, m->ready_max[0], m->ready_max[1], m->ready_age[0],
		m->ready_age[1], m->delay_heap, &m->nevict, m->nready_max, m->nready_age, m->rel_obs,
		&m->rel_obs_next, m->history, &m->history_seq, &m->history_next, &m->rss.checks, &m->rss.trim_count,
		&m->rss.released_bytes, &m->rss.peak_rss_bytes, &m->rss.last_rss_before, &m->rss.last_rss_after, &m->rss.last_budget_bytes, &m->lock,
		&m->launcher_async, &m->session_gen, &m->wal_next, &m->horizon, m->heat, &m->heat_decayed_us,
		&m->last_reap_us, &m->bgw_sample_ts_us, &m->bgw_other_cached, m->tail, &m->tail_next, m->clean,
		&m->clean_next, &m->tranche, &m->stats.reclaimed
	};
	memcpy(p, t, sizeof(t));
	for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
		p[87 + i] = &m->coalesced[i].n;
}
static TimestampTz host_now_cb(void) {
	return GetCurrentTimestamp();
}
static int host_pid_cb(void) {
	return MyProcPid;
}
static bool host_alive_cb(int pid) {
	return BackendPidGetProc(pid) != NULL;
}
static void host_wake_cb(int procno) {
	sift_shm_wake(procno);
}
static bool host_defer_cold_cb(Oid db) {
	return !sift_pacer_cold_ready(db, SIFT_TIER_P2, InvalidOid);
}
static int host_other_workers_cb(void) {
	return sift_worker_legacy_active();
}
const SiftMaintHost sift_maint_server_host = {
	.now = host_now_cb, .self_pid = host_pid_cb, .pid_alive = host_alive_cb, .spawn = sift_rs_maint_host_spawn,
	.wake = host_wake_cb, .defer_cold = host_defer_cold_cb, .note_starved = sift_pacer_note_starved,
	.clear_starved = sift_pacer_clear_starved, .should_yield = sift_rs_maint_host_should_yield,
	.pace = sift_rs_maint_host_pace, .other_workers = host_other_workers_cb,
	.effective_max = sift_rs_maint_server_effective_max,
};
#define MAINT_SQL_TRAMP(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { return sift_rs_maint_sql(fcinfo, id); }
#define MAINT_SQL_BODY(fn, id) \
	PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { return sift_rs_maint_sql(fcinfo, id); }
MAINT_SQL_TRAMP(sift_maint_queue, 0)
MAINT_SQL_TRAMP(sift_maint_pacer, 1)
MAINT_SQL_TRAMP(sift_maint_worker_blocker_sql, 2)
MAINT_SQL_TRAMP(sift_maint_blocker, 3)
MAINT_SQL_TRAMP(sift_rel_observability, 4)
MAINT_SQL_TRAMP(sift_runtime_capabilities, 5)
MAINT_SQL_TRAMP(sift_maint_rss, 6)
MAINT_SQL_TRAMP(sift_maint_history, 7)
MAINT_SQL_BODY(sift_promote, 8)
MAINT_SQL_BODY(sift_merge, 9)
PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg) {
	sift_rs_maint_sched_worker_main(DatumGetObjectId(main_arg));
}
PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg pg_attribute_unused()) {
	sift_rs_maint_sched_launcher_main();
}
PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg pg_attribute_unused()) {
	sift_rs_maint_startup_rescan_main();
}
void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra pg_attribute_unused(), void *arg) {
	sift_rs_maint_switch_segments_cb(meta, dir, arg);
}
static bool stamp_req_cb(SiftMetaPageData *meta, void *arg) {
	meta->maint_requested_at = *(TimestampTz *) arg;
	return true;
}
static bool bd_caller_cb(ItemPointer tid, void *state) {
	BulkDeleteCtx *bd = state;
	ResourceOwner saved = CurrentResourceOwner;
	bool		dead;
	CurrentResourceOwner = bd->caller;
	dead = bd->callback(tid, bd->callback_state);
	CurrentResourceOwner = saved;
	return dead;
}
static void owed_space_cb(Relation index, const void *ops, int message_level) {
	sift_maint_lock(index, true);
	sift_mops_reclaim_space(ops, index, message_level);
	sift_maint_unlock(index);
}
static void owed_xact_cb(XactEvent event, void *arg pg_attribute_unused()) {
	sift_rs_maint_owed_xact_cb((int) event);
}
static void pacer_tel_init_cb(SIFT_DSM_INIT_ARGS) {
	sift_rs_maint_pacer_tel_init_cb(ptr);
}
static void table_init_cb(SIFT_DSM_INIT_ARGS) {
	sift_rs_maint_table_init_cb(ptr);
}
static void helper_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_rs_maint_helper_exit_cb();
}
static void worker_term_sig(SIGNAL_ARGS) {
	worker_terminated = true;
#if PG_VERSION_NUM >= 190000
	die(postgres_signal_arg, pg_siginfo);
#else
	die(postgres_signal_arg);
#endif
}
static void worker_conn_err_cb(void *arg pg_attribute_unused()) {
	worker_connect_sqlstate = geterrcode();
}
static void worker_exit_cb(int code, Datum arg pg_attribute_unused()) {
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET(); {
		sift_rs_maint_worker_exit_cb(code, worker_terminated != 0, worker_connect_sqlstate);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}
static void launcher_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_rs_maint_launcher_exit_cb();
}
static void rel_hold_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_rs_maint_rel_hold_xact_cb(0, InvalidSubTransactionId, InvalidSubTransactionId);
}
static void rel_hold_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE)
		sift_rs_maint_rel_hold_xact_cb(ev == XACT_EVENT_COMMIT ? 1 : 0, InvalidSubTransactionId, InvalidSubTransactionId);
}
static void rel_hold_subxact_cb(SubXactEvent ev, SubTransactionId mySub, SubTransactionId parSub, void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_COMMIT_SUB || ev == SUBXACT_EVENT_ABORT_SUB)
		sift_rs_maint_rel_hold_xact_cb(ev == SUBXACT_EVENT_COMMIT_SUB ? 2 : 3, mySub, parSub);
}
static void drain_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_rs_maint_drain_exit_cb();
}
static void drain_utility_hook(PlannedStmt *pstmt, const char *queryString, bool readOnlyTree, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *queryEnv, DestReceiver *dest, QueryCompletion *qc) {
	void	   *u[8] = {pstmt, (void *) queryString, (void *) (uintptr_t) readOnlyTree, (void *) (uintptr_t) context, params, queryEnv, dest, qc};
	sift_rs_maint_drain_utility_cb(u);
}
static void recover_err(MemoryContext cx) {
	HOLD_INTERRUPTS();
	LWLockReleaseAll();
	ConditionVariableCancelSleep();
	pgstat_report_wait_end();
	EmitErrorReport();
	AbortOutOfAnyTransaction();
	MemoryContextSwitchTo(cx);
	FlushErrorState();
	RESUME_INTERRUPTS();
}

/* ---- Unified SIFT_HOST_TRY PG leaf dispatcher ---- */
static void
maint_leaf_a(uint32 op, SiftPmLeafArgs *a) {
	int64		s = a->i[0];
	if (op == 1) {
		if (s <= 6)
			a->u[0] = s == 0 ? ((const SiftMaintOps *) a->p[0])->is_index(a->p[1]) :
				s == 1 ? (uintptr_t) sift_store_immutable_extents(a->p[0], a->p[1], (int *) &a->i[1]) :
				s == 2 ? (uint64) ((const SiftMaintOps *) a->p[0])->promote_next(a->p[1], a->u[0] != 0, &a->u[1]) :
				s == 3 ? (uint64) ((const SiftMaintOps *) a->p[0])->merge_next(a->p[1], a->u[0] != 0, (SiftMergeGoal) a->i[2], a->u[1] != 0, &a->u[2]) :
				s == 4 ? ((const SiftMaintOps *) a->p[0])->seal(a->p[1], a->u[0] != 0) :
				s == 5 ? sift_worker_register((SiftWorkerKind) a->i[1], a->p[0] ? (const char *) a->p[0] : sift_worker_subject(a->p[1]), ObjectIdGetDatum((Oid) a->u[0])) :
				sift_index_out(a->p[0], (uint32) a->u[2]);
		else if (s == 7) {
			SiftDirSnapshot *snap = sift_dir_read(a->p[0]);
			a->p[1] = snap;
			a->i[1] = snap->nsegs;
			a->p[2] = snap->segs;
			a->i[2] = sift_dir_cap(&snap->meta);
			a->u[0] = snap->meta.flags;
			a->u[1] = (uint64) snap->meta.maint_requested_at;
		} else if (s == 8) {
			if (a->u[0] != 0)
				LockPage(a->p[0], SIFT_MAINT_LOCK_BLKNO, (LOCKMODE) a->i[1]);
			else if (!ConditionalLockPage(a->p[0], SIFT_MAINT_LOCK_BLKNO, (LOCKMODE) a->i[1])) {
				a->u[1] = 0;
				return;
			}
			AcceptInvalidationMessages();
			a->u[1] = 1;
		} else if (s == 9) {
			claim(a->p[0], a->u[0], true);
			unclaim(a->p[0], a->u[0]);
		} else if (s == 10) {
			if (a->i[1] >= 0)
				a->u[0] = sift_progress_begin(a->p[0], (SiftJob) a->i[1]);
			sift_progress_phase(a->p[0], a->p[1]);
		} else if (s == 11) {
			const SiftMaintOps *ops = a->p[0];
			const char *why = ops->rewrite_due(a->p[1]);
			a->p[2] = (void *) why;
			a->u[0] = why != NULL && (ops->rewrite_all == NULL || ops->rewrite_all(why));
		} else if (s == 12)
			sift_log_maint(a->p[0], a->u[0] != 0 ? psprintf(a->u[1] != 0 ? "rewrote (%s) the segments of" : "promoted (%s) the write buffer of", (const char *) a->p[1]) : (const char *) a->p[1], a->i[1], a->i[2], (int64) a->u[2]);
		else if (s == 13) {
			const SiftMaintSwitch *sw = a->p[0];
			if (sw->part_n > 0)
				sift_dir_part_replace(sw->old, sw->nold, &((SiftDirectoryData *) a->p[1])->segs[a->i[1] + sw->part_first], sw->part_n, sw->part_lo);
			else
				sift_dir_part_inherit(sw->old, sw->nold, &((SiftDirectoryData *) a->p[1])->segs[a->i[1]], (int) a->i[2]);
		} else if (s == 14) {
			const SiftMaintOps *ops = a->p[0];
			if (a->u[0] == 0) {
				if (ops && ops->switching)
					ops->switching(a->p[1], a->p[2], (int) a->i[1]);
			} else if (a->u[0] == 1)
				sift_dir_publish(a->p[1], &(SiftDirChange) {.fn = sift_maint_switch_segments, .arg = a->p[2], .release = a->p[3], .nrelease = (int) a->i[1], .nadd = (int) a->i[2], .extra = InvalidBuffer}, a->p[4]);
			else if (a->u[0] == 2) {
				if (ops && ops->switched)
					ops->switched(a->p[1]);
			} else if (a->u[0] == 3)
				sift_log_stall(a->p[0], a->i[1]);
			else if (a->u[0] == 4)
				sift_worker_ok(a->p[0], (SiftJob) a->i[1], a->i[2]);
			else if (a->u[0] == 5)
				CHECK_FOR_INTERRUPTS();
			else if (a->u[0] == 6)
				sift_meta_update(a->p[0], stamp_req_cb, &a->i[1]);
			else if (a->u[0] == 7)
				sift_worker_nap((long) a->i[1]);
			else if (a->u[0] == 8)
				a->u[1] = ((SiftWorkerStep) a->p[0]) ((Oid) a->u[2], a->i[1], a->u[3] != 0);
		}
	} else if (op == 2) {
		if (s == 0) {
			Oid			heap = IndexGetRelation((Oid) a->u[0], true);
			Relation	idx;
			SIFT_POINT("sift-maint-before-table-lock");
			if (OidIsValid(heap))
				LockRelationOid(heap, (LOCKMODE) a->i[1]);
			SIFT_POINT("sift-maint-after-table-lock");
			idx = try_index_open((Oid) a->u[0], (LOCKMODE) a->i[2]);
			if (idx == NULL && a->u[1] == 0)
				sift_rel_missing((Oid) a->u[0]);
			a->p[0] = idx;
			a->u[2] = idx != NULL && idx->rd_index->indrelid != heap;
			if (a->u[2])
				index_close(idx, (LOCKMODE) a->i[2]);
		} else if (s == 1) {
			Relation	idx = a->p[0];
			sift_refuse_partitioned_index(idx->rd_rel->relkind == RELKIND_PARTITIONED_INDEX, RelationGetRelationName(idx));
			sift_inspect_require_ready(idx);
			if (a->u[0] != 0)
				sift_check_maintain(RelationGetRelid(idx));
		} else if (s == 2) {
			LOCKTAG		tag;
			SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F9, (Oid) a->u[0], (SiftWorkerKind) a->i[1] == SIFT_WK_BM25_MAINT ? 4 : 3);
			if (a->u[1] == 0) {
				a->u[2] = LockAcquire(&tag, ExclusiveLock, true, true) == LOCKACQUIRE_NOT_AVAIL;
				if (!a->u[2])
					LockRelease(&tag, ExclusiveLock, true);
			} else if (a->u[1] == 1) {
				stay_held = tag;
				a->u[2] = LockAcquire(&stay_held, ExclusiveLock, true, true) != LOCKACQUIRE_NOT_AVAIL;
			} else
				LockRelease(&stay_held, ExclusiveLock, true);
		} else if (s == 3) {
			BulkDeleteCtx *bd = a->p[0];
			const SiftMaintOps *ops = bd->ops;
			SiftDirSnapshot *snap = a->p[1];
			int			idx = (int) a->i[1];
			if (a->u[0] == 0)
				a->u[1] = sift_quarantine_run(a->p[0], SIFT_SKIP_VACUUM, a->i[1] == 0 ? sift_rs_maint_bulkdelete_cb : a->i[1] == 1 ? sift_rs_maint_vaccleanup_cb : sift_rs_maint_owed_space_cb, a->p[1]);
			else if (a->u[0] == 1) {
				SIFT_BULKDELETE_GATE();
				a->u[1] = sift_index_known_out(bd->info->index);
				if (!a->u[1]) {
					if (snap->segs[idx].kind == SIFT_SEG_IMMUTABLE)
						ops->bulkdelete_immutable(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
					else
						ops->bulkdelete_wbuf(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
					SIFT_CLEAR_TEST_POINT();
				}
			} else if (a->u[0] == 2 && ops->bulkdelete_tomb)
				ops->bulkdelete_tomb(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
			else if (a->u[0] == 3)
				sift_dir_update(a->p[0], &(SiftDirChange) {.extra = InvalidBuffer});
			else if (a->u[0] == 4)
				ereport((int) a->i[2] == INFO ? INFO : DEBUG1, (errmsg("sift: VACUUM stopped at sift.vacuum_rewrite_limit after rewriting " UINT64_FORMAT " bytes", a->u[1]), errdetail("The parts left wait for the next pass.")));
			else if (a->u[0] == 5)
				a->p[1] = a->i[1] == 0 ? (void *) sift_mem_allocset_create(a->p[0], a->p[2]) : (void *) MemoryContextSwitchTo(a->p[0]);
			else if (a->u[0] == 6)
				a->u[1] = RelationGetNumberOfBlocks(a->p[0]);
			else if (a->u[0] == 7)
				sift_mem_init_sub(a->p[0], "index_vacuum", a->p[1], false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
			else if (a->u[0] == 8)
				sift_mem_assert_within(a->p[0]);
		} else if (s == 4) {
			const SiftMaintOps *ops = a->p[0];
			IndexVacuumInfo *info = a->p[1];
			Relation	idx = a->p[2];
			if (a->u[0] == 0 && ops->vacuum_seal)
				ops->vacuum_seal(idx);
			else if (a->u[0] == 1) {
				if (ops->vacuum_log)
					ops->vacuum_log(info);
				if (a->u[1] != 0 && ops->vacuum_skipped)
					ops->vacuum_skipped(idx, info->heaprel);
				if (ops->vacuum_heap)
					ops->vacuum_heap(idx, info->heaprel);
				if (ops->vacuum_net)
					ops->vacuum_net(idx);
			} else if (a->u[0] == 2) {
				SIFT_TEST_GATE(sift_test_cleanup_gate, 2);
				if (ops->vacuum_refresh)
					ops->vacuum_refresh(idx);
			} else if (a->u[0] == 3) {
				sift_recycle(idx);
				sift_maint_orphan_sweep(idx);
			} else if (a->u[0] == 4)
				a->u[1] = sift_vacuum_owes(info, owed_space_cb, ops);
			else if (a->u[0] == 5 && ops->vacuum_done)
				ops->vacuum_done(idx);
			else if (a->u[0] == 6) {
				if (ops->vacuum_rotate && sift_maint_buffer_above_shrink(idx)) {
					ops->vacuum_rotate(idx);
					promote_locked(ops, idx, false, false);
				}
				a->u[1] = sift_maint_shrink(idx, (int) a->i[1]);
			} else if (a->u[0] == 7)
				a->u[1] = ops->vacuum_truncate != NULL && ops->vacuum_truncate(idx);
			else if (a->u[0] == 8)
				sift_maint_space_rounds(idx, NULL, (int) a->i[1], a->u[1]);
			else if (a->u[0] == 9)
				a->u[1] = a->i[2] == 0 ? sift_maint_space_budget(idx, NULL, (int) a->i[1], 0) : sift_maint_cut_released(idx, (int) a->i[1]);
			else if (a->u[0] == 10)
				sift_maint_report_fallback(idx, (int) a->i[1], a->u[1], (BlockNumber) a->u[2]);
		} else if (s == 5) {
#ifdef SIFT_TESTING
			if (a->u[0] == 0 && sift_test_stay_gate) {
				SetCurrentStatementStartTimestamp();
				StartTransactionCommand();
				sift_test_wait(12);
				CommitTransactionCommand();
			} else if (a->u[0] == 1 && sift_test_phase_gate && sift_am_oid_is_derived(((Relation) a->p[0])->rd_rel->relam)) {
				elog(LOG, "sift test: derived delay=%d wal=%d memory=%d", (int) a->i[1], (int) a->i[2], sift_mem_maint_kb());
				sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_WORKER);
			} else if (a->u[0] == 2)
				elog(LOG, "sift test: throttle nap");
			else if (a->u[0] == 3 && sift_test_phase_gate) {
				if (a->u[1] != 0)
					sift_test_phase_wait(SIFT_F2_GATE_SCOPE);
				sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_PART);
			} else if (a->u[0] == 4)
				elog(DEBUG1, "sift test: autovacuum step peak aux_workers=%d", (int) a->i[1]);
			else if (a->u[0] == 5)
				sift_test_maint_snapshot_gate((SiftMaintKind) a->i[1]);
			else if (a->u[0] == 6)
				elog(DEBUG1, "sift derived claim=%u wal=" UINT64_FORMAT " yielded=%d", (Oid) a->u[1], a->u[2], (int) a->i[1]);
#endif
		}
	} else if (op == 3) {
		if (s <= 5)
			a->u[0] = s == 0 ? (uintptr_t) sift_dsm_try(a->p[1], (Size) a->u[0], a->u[1] == 0 ? pacer_tel_init_cb : table_init_cb) :
				s == 1 ? ((SiftBackendVisit) a->p[0]) (a->p[1], a->p[2]) :
				s == 2 ? sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, (int) a->i[1], (int) a->i[2]) :
				s == 3 ? U64FromFullTransactionId(sift_horizon(a->p[0])) :
				s == 4 ? U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL))) :
				(uintptr_t) (a->i[1] == 0 ? GetLatestSnapshot() : (ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot()));
		else if (s == 6) {
			Oid			tbl = ((Relation) a->p[0])->rd_index ? ((Relation) a->p[0])->rd_index->indrelid : RelationGetRelid((Relation) a->p[0]);
			HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(tbl));
			a->u[0] = HeapTupleIsValid(tup);
			if (a->u[0]) {
				a->u[1] = XidFromFullTransactionId(ReadNextFullTransactionId());
				a->u[2] = ((Form_pg_class) GETSTRUCT(tup))->relfrozenxid;
				a->i[1] = autovacuum_freeze_max_age;
				ReleaseSysCache(tup);
			}
		} else if (s == 7) {
			MemoryContext old = MemoryContextSwitchTo(sift_cache_create_context("sift cache maintenance ring"));
			sift_maint_ring = GetAccessStrategy(BAS_VACUUM);
			MemoryContextSwitchTo(old);
		} else if (s == 8) {
			if (a->u[0] == 0) {
				ConfigReloadPending = false;
				ProcessConfigFile(PGC_SIGHUP);
				if (a->u[1] != 0 && AmAutoVacuumWorkerProcess())
					VacuumUpdateCosts();
			} else if (a->u[0] == 1)
				sift_wait(SIFT_WAIT_MAINT_PACE, a->i[1]);
			else if (a->u[0] == 2)
				sift_shm_register_before_exit(a->i[1] == 0 ? helper_exit_cb : a->i[1] == 1 ? worker_exit_cb : a->i[1] == 2 ? launcher_exit_cb : a->i[1] == 3 ? rel_hold_exit_cb : drain_exit_cb, (Datum) 0);
			else if (a->u[0] == 3) {
				sift_xact_callback(a->i[1] == 0 ? owed_xact_cb : rel_hold_xact_cb, NULL);
				if (a->i[1] != 0)
					sift_subxact_callback(rel_hold_subxact_cb, NULL);
			} else if (a->u[0] == 4) {
				a->p[0] = table_open((Oid) a->u[1], ShareUpdateExclusiveLock);
				a->p[1] = index_open((Oid) a->u[2], RowExclusiveLock);
				PushActiveSnapshot(GetTransactionSnapshot());
			} else {
				Relation	idx = a->p[1];
				if (a->u[1] != 0)
					sift_vac_update_relstats(idx, RelationGetNumberOfBlocks(idx), idx->rd_rel->reltuples, 0, 0, false, InvalidTransactionId, InvalidMultiXactId, NULL, NULL, false);
				PopActiveSnapshot();
				index_close(idx, NoLock);
				table_close(a->p[0], NoLock);
			}
		} else if (s == 9) {
			if (a->i[1] == 0)
				SIFT_DAMAGE_OTHER_DATA(errmsg("%s", (const char *) a->p[0]));
			else if (a->i[1] == 1)
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("%s", (const char *) a->p[0])));
			else if (a->i[1] == 2)
				ereport(WARNING, (errmsg("sift: maintenance for (db=%u rel=%u kind=%u) crashed the server %u times; scheduling quarantine", (unsigned) a->u[1], (unsigned) a->u[2], (unsigned) a->u[3], (unsigned) a->u[4])));
			else if (a->i[1] == 3)
				ereport(LOG, (errmsg("sift: maintenance crash marker found for (db=%u rel=%u kind=%u), backing off for " INT64_FORMAT " ms (crash %u/3)", (unsigned) a->u[1], (unsigned) a->u[2], (unsigned) a->u[3], a->i[2], (unsigned) a->u[4])));
			else if (a->i[1] == 4)
				ereport(LOG, (errmsg("sift: maintenance worker build %s differs from scheduler build %.15s", (const char *) a->p[0], (const char *) a->p[1]), errhint("Restart PostgreSQL to load the same pg_sift library in all processes.")));
			else if (a->i[1] == 5)
				ereport(a->u[0] != 0 ? LOG : DEBUG1, (errmsg("sift maintenance pacer defers background space and structural work (%u client backends running, a step of the worker sleeps %u ms)", (uint32) a->u[1], (uint32) a->u[2])));
			else if (a->i[1] == 6)
				elog(DEBUG1, "sift maintenance worker rss trim: before=" UINT64_FORMAT " after=" UINT64_FORMAT " released=" UINT64_FORMAT " budget=" UINT64_FORMAT, a->u[0], a->u[1], a->u[2], a->u[3]);
			else
				elog(DEBUG1, "%s", (const char *) a->p[0]);
		}
	}
}

static void
maint_leaf_b(uint32 op, SiftPmLeafArgs *a) {
	int64		s = a->i[0];
	if (op == 4) {
		if (s == 0) {
			int			ev = WaitLatch(MyLatch, a->i[1] < 0 ? (WL_LATCH_SET | WL_EXIT_ON_PM_DEATH) : (WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH), (long) a->i[1], sift_wait_event(SIFT_WAIT_NAP));
			if (a->u[0] != 0)
				ResetLatch(MyLatch);
			CHECK_FOR_INTERRUPTS();
			a->u[1] = (ev & WL_TIMEOUT) != 0;
		} else if (s == 1) {
			BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS, .bgw_start_time = BgWorkerStart_RecoveryFinished, .bgw_restart_time = 10};
			if (a->u[0] != 0) {
				bw.bgw_flags |= BGWORKER_BACKEND_DATABASE_CONNECTION;
#ifdef BGWORKER_INTERRUPTIBLE
				bw.bgw_flags |= BGWORKER_INTERRUPTIBLE;
#endif
				bw.bgw_restart_time = BGW_NEVER_RESTART;
				bw.bgw_main_arg = ObjectIdGetDatum((Oid) a->u[1]);
				if (a->p[3] != NULL)
					memcpy(bw.bgw_extra, a->p[3], sizeof(SiftMaintTicket));
				strlcpy(bw.bgw_extra + SIFT_BGW_BUILD_OFFSET, sift_dsm_code_id(), SIFT_DSM_CODE_ID_BYTES);
			}
			snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
			snprintf(bw.bgw_function_name, BGW_MAXLEN, "%s", (const char *) a->p[0]);
			snprintf(bw.bgw_name, BGW_MAXLEN, "%s", (const char *) a->p[1]);
			strlcpy(bw.bgw_type, (const char *) a->p[2], BGW_MAXLEN);
			if (a->u[0] != 0)
				a->u[2] = RegisterDynamicBackgroundWorker(&bw, NULL);
			else
				RegisterBackgroundWorker(&bw);
		} else if (s == 2) {
			if (a->u[0] == 0) {
				pqsignal(SIGTERM, a->i[1] == 0 ? worker_term_sig : die);
				pqsignal(SIGHUP, SignalHandlerForConfigReload);
				BackgroundWorkerUnblockSignals();
			} else if (a->u[0] == 1) {
				ErrorContextCallback ce = {.previous = error_context_stack, .callback = worker_conn_err_cb};
				error_context_stack = &ce;
				BackgroundWorkerInitializeConnectionByOid((Oid) a->u[1], InvalidOid, 0);
				error_context_stack = ce.previous;
				sift_shm_exit_after_connect();
			} else if (a->u[0] == 2) {
				BackgroundWorkerInitializeConnection(NULL, NULL, 0);
				sift_shm_exit_after_connect();
			} else if (a->u[0] == 3) {
				SetCurrentStatementStartTimestamp();
				StartTransactionCommand();
			} else if (a->u[0] == 4)
				CommitTransactionCommand();
			else if (a->u[0] == 5)
				PushActiveSnapshot(GetTransactionSnapshot());
			else if (a->u[0] == 6)
				PopActiveSnapshot();
			else if (a->u[0] == 7)
				sift_maint_storage_failed(a->p[0], a->p[1]);
			else if (a->u[0] == 8)
				sift_maint_rescan_db();
			else if (a->u[0] == 9)
				relation_close(a->p[0], (LOCKMODE) a->i[1]);
			else if (a->u[0] == 10)
				index_close(a->p[0], (LOCKMODE) a->i[1]);
			else if (a->u[0] == 11)
				sift_require_writable(a->p[0]);
			else
				a->u[1] = a->u[0] == 12 ? sift_derived_step((Oid) a->u[2]) : a->u[0] == 13 ? sift_derived_reclaim(a->p[0], a->p[1]) : a->u[0] == 14 ? sift_maint_storage_step(a->p[0], a->p[1]) : a->u[0] == 15 ? (uintptr_t) try_relation_open((Oid) a->u[2], NoLock) : a->u[0] == 16 ? (uintptr_t) relation_open(sift_rel_must_exist((Oid) a->u[2]), AccessShareLock) : a->u[0] == 17 ? sift_maintain_f2((Oid) a->u[2], a->p[0], a->u[3] != 0, (int32 *) &a->i[1], (int32 *) &a->i[2]) : a->u[0] == 18 ? (uint64) ((const SiftMaintOps *) a->p[0])->merge_locked(a->p[1], a->u[2] != 0) : a->u[0] == 19 ? sift_meta_peek_format(a->p[0]).major : a->u[0] == 20 ? ((SiftMaintStepFn) a->p[0]) (a->p[1], a->p[2]) : a->u[0] == 21 ? (uintptr_t) guc_malloc(LOG, (Size) a->u[2]) : strcmp(GetConfigOptionResetString("sift.async_maintenance"), "off") == 0;
		} else if (s == 3) {
			if (a->u[0] == 0) {
				Oid			heap = IndexGetRelation((Oid) a->u[1], true);
				LOCKMODE	mode = (LOCKMODE) a->i[1];
				a->u[2] = 0;
				SIFT_POINT("sift-maint-f2-before-table-lock");
				if (OidIsValid(heap) && !ConditionalLockRelationOid(heap, mode))
					return;
				SIFT_POINT("sift-maint-f2-after-table-lock");
				if (ConditionalLockRelationOid((Oid) a->u[1], mode)) {
					if (IndexGetRelation((Oid) a->u[1], true) == heap) {
						a->u[2] = 1;
						a->u[3] = heap;
						return;
					}
					UnlockRelationOid((Oid) a->u[1], mode);
				}
				if (OidIsValid(heap))
					UnlockRelationOid(heap, mode);
			} else if (a->u[0] == 1) {
				Relation	pg_db = table_open(DatabaseRelationId, AccessShareLock);
				TableScanDesc scan = table_beginscan_catalog(pg_db, 0, NULL);
				HeapTuple	tup;
				while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL) {
					Form_pg_database d = (Form_pg_database) GETSTRUCT(tup);
					if (d->datallowconn && !d->datistemplate && !database_is_invalid_form(d))
						sift_maint_rescan_database(a->p[0], d->oid);
				}
				table_endscan(scan);
				table_close(pg_db, AccessShareLock);
			} else if (a->u[0] == 2)
				((void (*) (SiftPacerTier)) a->p[0]) ((SiftPacerTier) a->i[1]);
			else if (a->u[0] == 3) {
				void	  **u = a->p[0];
				(prev_utility ? prev_utility : standard_ProcessUtility) (u[0], u[1], u[2] != NULL, (ProcessUtilityContext) (uintptr_t) u[3], u[4], u[5], u[6], u[7]);
			} else if (a->u[0] == 4) {
				prev_utility = ProcessUtility_hook;
				ProcessUtility_hook = drain_utility_hook;
			} else {
				Node	   *stmt = ((PlannedStmt *) a->p[0])->utilityStmt;
				const char *name = NULL;
				a->u[1] = 0;
				a->u[2] = InvalidOid;
				if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_SCHEMA) {
					RenameStmt *rn = castNode(RenameStmt, stmt);
					Oid			ext = get_extension_oid("pg_sift", true), nsp = get_namespace_oid(rn->subname, true);
					if (OidIsValid(ext) && OidIsValid(nsp) && get_extension_schema(ext) == nsp)
						ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("cannot rename schema \"%s\": it holds the objects of extension \"pg_sift\"", rn->subname), errdetail("The functions and the library of the extension look their objects up by the name of the schema.")));
				} else if (IsA(stmt, TransactionStmt) && castNode(TransactionStmt, stmt)->kind == TRANS_STMT_COMMIT_PREPARED)
					a->u[1] = 1;
				else if (IsA(stmt, DropStmt)) {
					DropStmt   *ds = castNode(DropStmt, stmt);
					if (ds->removeType == OBJECT_EXTENSION)
						foreach_node(String, sn, ds->objects)
							if (strcmp(strVal(sn), "pg_sift") == 0)
								a->u[2] = MyDatabaseId;
					a->u[1] = 2;
				} else if (IsA(stmt, DropdbStmt)) {
					name = castNode(DropdbStmt, stmt)->dbname;
					a->u[1] = 3;
				} else if (IsA(stmt, CreatedbStmt)) {
					name = "template1";
					foreach_node(DefElem, opt, castNode(CreatedbStmt, stmt)->options)
						if (strcmp(opt->defname, "template") == 0 && opt->arg != NULL)
							name = defGetString(opt);
				} else if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_DATABASE)
					name = castNode(RenameStmt, stmt)->subname;
				else if (IsA(stmt, AlterDatabaseStmt))
					foreach_node(DefElem, opt, castNode(AlterDatabaseStmt, stmt)->options)
						if (strcmp(opt->defname, "tablespace") == 0) {
							name = castNode(AlterDatabaseStmt, stmt)->dbname;
							break;
						}
				if (name != NULL)
					a->u[2] = get_database_oid(name, true);
			}
		} else if (s == 4) {
			MemoryContext cx = CurrentMemoryContext;
			if (a->u[0] == 0) {
				int volatile n = 0;
				PG_TRY();
				{
					n = sift_maint_run(a->p[0], &sift_maint_server_host, (Oid) a->u[1], 16, sift_rs_maint_paced_step, NULL, a->p[1]);
				}
				PG_CATCH();
				{
					ErrorData  *ed;
					MemoryContextSwitchTo(cx);
					ed = CopyErrorData();
					recover_err(cx);
					sift_rs_maint_run_catch_cb(a->p[0], ed);
					FreeErrorData(ed);
				}
				PG_END_TRY();
				a->i[1] = n;
			} else if (a->u[0] == 1) {
				PG_TRY();
				{
					if (a->i[1] == 0)
						sift_maint_step_failed(a->p[0], a->p[1]);
					else
						sift_maint_rescan_db();
				}
				PG_CATCH();
				{
					recover_err(cx);
				}
				PG_END_TRY();
			} else if (a->u[0] == 2) {
				HOLD_INTERRUPTS();
				SIFT_PG_TRY_QUIET();
				{
					if (a->i[1] == 0)
						sift_maint_wake_here();
					else {
						if (a->u[1] != 0)
							sift_maint_rel_purge_vacuum(a->p[0], (Oid) a->u[2], (Oid) a->u[3], a->u[4]);
						sift_maint_rel_release(a->p[0], &sift_maint_server_host, (Oid) a->u[2], (Oid) a->u[3]);
					}
				}
				SIFT_PG_CATCH_QUIET();
				{
					FlushErrorState();
				}
				SIFT_PG_END_TRY_QUIET();
				RESUME_INTERRUPTS();
			} else {
				PG_TRY();
				{
					if (a->i[1] == 0)
						sift_rs_maint_vaccleanup_body_cb(a->p[0]);
					else if (a->i[1] == 1)
						sift_rs_maint_online_fallback_body(a->p[0], a->p[1], (int) a->i[2]);
					else
						sift_rs_maint_rel_vac_wait_body(a->p[0], (Oid) a->u[1]);
				}
				PG_CATCH();
				{
					if (a->i[1] == 1)
						sift_maint_online_fallback(false);
					else
						sift_maint_rel_vacuum_end((Oid) a->u[1], false, false);
					PG_RE_THROW();
				}
				PG_END_TRY();
			}
		}
	} else if (op == 5) {
		FunctionCallInfo fc = a->p[0];
		if (s == 0) {
			InitMaterializedSRF(fc, 0);
			sift_api_check_desc(((ReturnSetInfo *) fc->resultinfo)->setDesc, a->p[1], (int) a->i[1], (int) a->i[2]);
		} else if (s == 1)
			tuplestore_putvalues(((ReturnSetInfo *) fc->resultinfo)->setResult, ((ReturnSetInfo *) fc->resultinfo)->setDesc, a->p[1], a->p[2]);
		else if (s == 2) {
			TupleDesc	desc;
			SIFT_INVARIANT(get_call_result_type(fc, NULL, &desc) == TYPEFUNC_COMPOSITE, "%s must return a row", (const char *) a->p[2]);
			sift_api_check_desc(desc, a->p[1], (int) a->i[1], (int) a->i[1]);
			a->u[0] = a->u[1] != 0 ? sift_may_read_stats() : sift_may_inspect_rel((Oid) a->u[2]);
		} else if (s == 3) {
			SiftApiAm	am = 0;
			a->u[0] = (a->u[1] != 0 || IsTransactionState()) && sift_api_am_by_oid(sift_relid_relam((Oid) a->u[2]), &am);
			a->i[1] = (int) am;
		} else
			a->u[0] = s == 4 ? (uint64) sift_result_row(fc, a->p[1], a->p[2]) : s == 5 ? (uint64) PointerGetDatum(cstring_to_text(a->p[0])) : s == 6 ? (sift_may_inspect_rel((Oid) a->u[1]) && (a->u[2] == 0 || SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) a->u[1])))) : s == 7 ? (uintptr_t) pstrdup(a->p[0]) : (uintptr_t) unpack_sql_state((int) a->i[1]);
	}
}

SiftStatus
sift_maint_leaf_op(uint32 op, SiftPmLeafArgs *a, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st);
	{
		if (op <= 3)
			maint_leaf_a(op, a);
		else
			maint_leaf_b(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Infallible PG struct / atomic / GUC / backend-activity query dispatcher ---- */
uint64
sift_maint_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0) {
	uint64	   *o = (uint64 *) p1;
	if (op == 1)
		return i0 == 0 ? (uint64) GetCurrentTimestamp() : i0 == 1 ? (uint64) MyDatabaseId : i0 == 2 ? (uint64) (int64) MyProcPid : i0 == 3 ? (uint64) (int64) MyProcNumber : i0 == 4 ? (uint64) (int64) MyBackendType : i0 == 5 ? (uint64) RecoveryInProgress() : i0 == 6 ? (uint64) IsUnderPostmaster : i0 == 7 ? (uint64) IsInParallelMode() : i0 == 8 ? (uint64) IsParallelWorker() : i0 == 9 ? (uint64) AmAutoVacuumWorkerProcess() : i0 == 10 ? (uint64) ActiveSnapshotSet() : i0 == 11 ? (uint64) (int64) max_worker_processes : i0 == 12 ? (uint64) (int64) max_wal_senders : i0 == 13 ? (uint64) SyncRepRequested() : i0 == 14 ? (uint64) XLogStandbyInfoActive() : i0 == 15 ? (uint64) pgWalUsage.wal_bytes : i0 == 16 ? (uint64) (uintptr_t) DataDir : i0 == 17 ? (uint64) ConfigReloadPending : i0 == 18 ? (uint64) proc_exit_inprogress : i0 == 19 ? (uint64) (MyBEEntry != NULL) : i0 == 20 ? (uint64) (MyProc != NULL) : i0 == 21 ? (uint64) (int64) MaxBackends : i0 == 22 ? (uint64) GetCurrentSubTransactionId() : (uint64) GetTopTransactionIdIfAny();
	if (op == 2)
		return i0 == 0 ? (uint64) sift_async_maintenance : i0 == 1 ? (uint64) (int64) sift_maintenance_naptime : i0 == 2 ? (uint64) (int64) sift_maintenance_cost_delay : i0 == 3 ? (uint64) (int64) sift_maintenance_wal_rate : i0 == 4 ? (uint64) sift_standby_conflicts : i0 == 5 ? (uint64) (int64) sift_vacuum_rewrite_limit : i0 == 6 ? (uint64) sift_limit_or(maint_backoff_ms, 3600000) : i0 == 7 ? (uint64) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS) : i0 == 8 ? (uint64) (uintptr_t) &sift_maint_server_host : i0 == 9 ? (uint64) PG_CACHE_LINE_SIZE : i0 == 10 ? (uint64) sift_max_derived_workers : i0 == 11 ? (uint64) (uintptr_t) (MyBgworkerEntry ? MyBgworkerEntry->bgw_extra : NULL) : i0 == 12 ? (uint64) (BLCKSZ + SizeOfXLogRecord + MaxSizeOfXLogRecordBlockHeader) : i0 == 13 ? (uint64) GetXLogInsertRecPtr() : i0 == 14 ? (uint64) RelationGetRelid((Relation) p0) : i0 == 15 ? (uint64) ((Relation) p0)->rd_index->indrelid : i0 == 16 ? (uint64) ((Relation) p0)->rd_rel->relpersistence : i0 == 17 ? (uint64) (uintptr_t) RelationGetRelationName((Relation) p0) : i0 == 18 ? (uint64) ((Relation) p0)->rd_rel->relam : i0 == 19 ? (uint64) GetTopTransactionId() : i0 == 20 ? (uint64) (uintptr_t) GetBackgroundWorkerTypeByPid((int) (uintptr_t) p0) : i0 == 21 ? (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdIsInProgress((TransactionId) (uintptr_t) p0)) : (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdDidAbort((TransactionId) (uintptr_t) p0));
	if (op == 3) {
		if (i0 == 0) {
			LOCKMODE	lm = (LOCKMODE) (uintptr_t) p1;

			UnlockPage((Relation) p0, SIFT_MAINT_LOCK_BLKNO, lm);
		} else if (i0 == 1) {
			Relation	relation = (Relation) p0;
			return (uint64) RelationNeedsWAL(relation);
		} else if (i0 == 2) {
			struct config_generic *g = find_option("sift.async_maintenance", false, true, LOG);
			return g != NULL ? (uint64) g->source : (uint64) PGC_S_DEFAULT;
		} else if (i0 == 3) {
			instr_time	now;
			INSTR_TIME_SET_CURRENT(now);
			return INSTR_TIME_GET_MICROSEC(now);
		} else if (i0 == 4) {
#ifdef __linux__
			cpu_set_t	allowed;
			if (sched_getaffinity(0, sizeof(allowed), &allowed) == 0)
				return (uint64) CPU_COUNT(&allowed);
#endif
			return (uint64) Max((int) sysconf(_SC_NPROCESSORS_ONLN), 1);
		} else if (i0 == 5) {
#ifdef SCHED_BATCH
			struct sched_param sp = {0};
			(void) sched_setscheduler(0, SCHED_BATCH, &sp);
#endif
			errno = 0;
			int			prio = getpriority(PRIO_PROCESS, 0);
			(void) setpriority(PRIO_PROCESS, 0, (prio != -1 || errno == 0) ? Min(19, prio + 10) : 10);
		} else if (i0 == 6)
			proc_exit((int) (uintptr_t) p0);
		else if (i0 == 7)
			ResetLatch(MyLatch);
		else if (i0 == 8)
			(void) kill((pid_t) (uintptr_t) p0, SIGTERM);
		else if (i0 == 9) {
			const PgBackendStatus *s = &MyBEEntry[(int) (uintptr_t) p0 - MyProcNumber];
			SiftBackendActivity *act = (SiftBackendActivity *) p1;
			int			before, after;
			do {
				pgstat_begin_read_activity(s, before);
				*act = (SiftBackendActivity) {s->st_backendType, s->st_state, s->st_databaseid, s->st_procpid, s->st_activity_start_timestamp};
				pgstat_end_read_activity(s, after);
			} while (!pgstat_read_activity_complete(before, after));
			return act->pid > 0;
		} else if (i0 == 10) {
			WalSnd	   *w = &WalSndCtl->walsnds[(int) (uintptr_t) p0];
			SpinLockAcquire(&w->mutex);
			*(CWalSenderSample *) p1 = (CWalSenderSample) {.pid = w->pid, .is_physical = w->kind == REPLICATION_KIND_PHYSICAL, .is_catchup_or_streaming = w->state == WALSNDSTATE_CATCHUP || w->state == WALSNDSTATE_STREAMING, .sync_priority = w->sync_standby_priority, .apply_lsn = w->apply, .write_lsn = w->write, .flush_lsn = w->flush};
			SpinLockRelease(&w->mutex);
		} else if (i0 == 11) {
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
		} else if (i0 == 12) {
			FunctionCallInfo fcinfo = (FunctionCallInfo) p0;
			memcpy(o, (uint64[4]) {PG_NARGS(), PG_NARGS() > 0 ? PG_ARGISNULL(0) : 1, PG_NARGS() > 0 && !PG_ARGISNULL(0) ? PG_GETARG_OID(0) : 0, PG_NARGS() > 1 && !PG_ARGISNULL(1) ? PG_GETARG_BOOL(1) : 0}, 32);
		} else if (i0 == 13)
			memcpy(o, (uint64[3]) {(uint32) ((const ErrorData *) p0)->sqlerrcode, (uintptr_t) ((const ErrorData *) p0)->message, (uintptr_t) ((const ErrorData *) p0)->detail}, 24);
		else if (i0 == 14) {
#ifdef SIFT_TESTING
			memcpy(o, (uint64[6]) {(uint64) (int64) sift_test_room_segments, sift_test_cut_with_standby, (uintptr_t) sift_test_maint_crash, (uintptr_t) &sift_maint_wait_max_us, sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "bm25_short_dead") != NULL, (uintptr_t) (p0 ? &((SiftMaintShmem *) p0)->test_watch : NULL)}, 48);
#endif
		} else {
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
		}
		return 1;
	}
	if (op == 4) {
		if (i0 == 7) {
			bool		found = false;
			(void) sift_u64set_probe(p0, (uint64) (uintptr_t) p1, &found);
			return found;
		}
		if (i0 <= 6 || i0 == 12 || i0 == 14)
			return i0 == 0 ? (uintptr_t) CurrentMemoryContext :
				i0 == 1 ? (uintptr_t) CurrentResourceOwner :
				i0 == 2 ? (sift_shm_lock(&((SiftMaintShmem *) p0)->lock), 1) :
				i0 == 3 ? (sift_shm_lock_shared(&((SiftMaintShmem *) p0)->lock), 1) :
				i0 == 4 ? (sift_shm_unlock(&((SiftMaintShmem *) p0)->lock), 1) :
				i0 == 5 ? (uint64) sift_shm_my_procno() :
				i0 == 6 ? (uintptr_t) sift_maint_options((Relation) p0) :
				i0 == 12 ? (((const SiftMaintOps *) p0)->merge_locked != NULL) :
				(((const WalSnd *) p0)->pid != 0 && ((const WalSnd *) p0)->kind == REPLICATION_KIND_PHYSICAL && (((const WalSnd *) p0)->state == WALSNDSTATE_CATCHUP || ((const WalSnd *) p0)->state == WALSNDSTATE_STREAMING));
		if (i0 == 13)
			((FunctionCallInfo) p0)->isnull = true;
		else if (i0 == 15)
			return (uint64) (int64) sift_tranche_new((const char *) p0);
		else if (i0 == 16)
			sift_tranche_register((int) (int64) (uintptr_t) p0, (const char *) p1);
#ifdef SIFT_TESTING
		else if (i0 == 8 || i0 == 9) {
			SiftMaintShmem *m = (SiftMaintShmem *) p0;
			const SiftMaintSlot *sl = p1;
			if (sl->db == m->test_watch.db && sl->rel == m->test_watch.rel && (m->test_watch.kind == SIFT_MK_N || sl->kind == m->test_watch.kind)) {
				if (i0 == 8)
					m->test_watch.enqueued++;
				else
					sift_maint_test_watch_attempt(&m->test_watch, sl->part_id);
			}
		} else if (i0 == 10) {
			SiftMaintShmem *m = (SiftMaintShmem *) p0;
			int			sw = sift_maint_worker_by_pid(m, (int) (int64) o[0]);
			const int  *wakes = (const int *) (uintptr_t) o[1];
			if (sw >= 0)
				for (int k = 0; k < (int) (int64) o[2]; k++)
					pg_atomic_fetch_add_u64(wakes[k] == m->worker[sw].procno ? &m->test_watch.self_wakes : &m->test_watch.peer_wakes, 1);
		} else if (i0 == 11)
			pg_atomic_fetch_add_u64(&((SiftMaintShmem *) p0)->test_watch.idle_rounds, 1);
#endif
		return 1;
	}
	return 0;
}
