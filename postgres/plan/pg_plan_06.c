/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "utils/sortsupport.h"
#include "utils/typcache.h"
#include <math.h>
#include "access/table.h"
#include "catalog/pg_proc_d.h"
#include "parser/scansup.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/uuid.h"
#include "agg/ext.h"
#include "agg/ffi.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"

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
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/page.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/ffi.h"

extern const struct {
	void (*sift_rs_maint_worker_exit_cb)(int code, bool term, int conn_sqlstate);
	void (*sift_rs_maint_launcher_exit_cb)(void);
	void (*sift_rs_maint_run_catch_cb)(void *m, const ErrorData *err);
	void (*sift_rs_maint_sched_worker_main)(Oid db);
	void (*sift_rs_maint_sched_launcher_main)(void);
} sift_fn_tbl_19_runtime_loops;
#define sift_rs_maint_worker_exit_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_worker_exit_cb)
#define sift_rs_maint_launcher_exit_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_launcher_exit_cb)
#define sift_rs_maint_run_catch_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_run_catch_cb)
#define sift_rs_maint_sched_worker_main (sift_fn_tbl_19_runtime_loops.sift_rs_maint_sched_worker_main)
#define sift_rs_maint_sched_launcher_main (sift_fn_tbl_19_runtime_loops.sift_rs_maint_sched_launcher_main)

static inline void sift_maint_rss_init(SiftMaintShmem *m) {
	pg_atomic_init_u64(&m->rss.checks, 0);
	pg_atomic_init_u64(&m->rss.trim_count, 0);
	pg_atomic_init_u64(&m->rss.released_bytes, 0);
	pg_atomic_init_u64(&m->rss.peak_rss_bytes, 0);
	pg_atomic_init_u64(&m->rss.last_rss_before, 0);
	pg_atomic_init_u64(&m->rss.last_rss_after, 0);
	pg_atomic_init_u64(&m->rss.last_budget_bytes, 0);
}

#define MAINT_MAGIC 0x53464D51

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
extern Datum sift_rs_maint_sql(FunctionCallInfo fcinfo, int32 which);
extern void sift_rs_maint_startup_rescan_main(void);
extern void sift_rs_maint_switch_segments_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, void *arg);
extern void sift_rs_maint_bulkdelete_cb(void *arg);
extern void sift_rs_maint_vaccleanup_cb(void *arg);
extern void sift_rs_maint_owed_space_cb(void *arg);
extern void sift_rs_maint_owed_xact_cb(int event);
extern void sift_rs_maint_pacer_tel_init_cb(void *ptr);
extern void sift_rs_maint_table_init_cb(void *ptr);
extern void sift_rs_maint_helper_exit_cb(void);
extern void sift_rs_maint_rel_hold_xact_cb(int kind, SubTransactionId my_sub, SubTransactionId parent_sub);
extern void sift_rs_maint_drain_exit_cb(void);
extern void sift_rs_maint_drain_utility_cb(void *uargs);
extern bool sift_rs_maint_host_spawn(Oid db, SiftMaintTicket t);
extern bool sift_rs_maint_host_should_yield(SiftPacerTier tier, TimestampTz now);
extern void sift_rs_maint_host_pace(SiftPacerTier tier);
extern int	sift_rs_maint_server_effective_max(SiftMaintShmem *m);
extern SiftMaintStep sift_rs_maint_paced_step(const SiftMaintClaim *claim, void *arg);

/* ---- SiftMaintShmem size/init & unified 80-slot pointer extractor ---- */
Size sift_maint_shmem_size(void) { return sizeof(SiftMaintShmem); }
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
static TimestampTz host_now_cb(void) { return GetCurrentTimestamp(); }
static int host_pid_cb(void) { return MyProcPid; }
static bool host_alive_cb(int pid) { return BackendPidGetProc(pid) != NULL; }
static void host_wake_cb(int procno) { sift_shm_wake(procno); }
static bool host_defer_cold_cb(Oid db) { return !sift_pacer_cold_ready(db, SIFT_TIER_P2, InvalidOid); }
static int host_other_workers_cb(void) { return sift_worker_legacy_active(); }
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
PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg pg_attribute_unused()) { sift_rs_maint_sched_launcher_main(); }
PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg pg_attribute_unused()) { sift_rs_maint_startup_rescan_main(); }
void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra pg_attribute_unused(), void *arg) { sift_rs_maint_switch_segments_cb(meta, dir, arg); }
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
static void owed_xact_cb(XactEvent event, void *arg pg_attribute_unused()) { sift_rs_maint_owed_xact_cb((int) event); }
static void pacer_tel_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_maint_pacer_tel_init_cb(ptr); }
static void table_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_maint_table_init_cb(ptr); }
static void helper_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_maint_helper_exit_cb(); }
static void worker_term_sig(SIGNAL_ARGS) {
	worker_terminated = true;
#if PG_VERSION_NUM >= 190000
	die(postgres_signal_arg, pg_siginfo);
#else
	die(postgres_signal_arg);
#endif
}
static void worker_conn_err_cb(void *arg pg_attribute_unused()) { worker_connect_sqlstate = geterrcode(); }
static void worker_exit_cb(int code, Datum arg pg_attribute_unused()) {
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET(); {
		sift_rs_maint_worker_exit_cb(code, worker_terminated != 0, worker_connect_sqlstate);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}
static void launcher_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_maint_launcher_exit_cb(); }
static void rel_hold_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_maint_rel_hold_xact_cb(0, InvalidSubTransactionId, InvalidSubTransactionId); }
static void rel_hold_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE)
		sift_rs_maint_rel_hold_xact_cb(ev == XACT_EVENT_COMMIT ? 1 : 0, InvalidSubTransactionId, InvalidSubTransactionId);
}
static void rel_hold_subxact_cb(SubXactEvent ev, SubTransactionId mySub, SubTransactionId parSub, void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_COMMIT_SUB || ev == SUBXACT_EVENT_ABORT_SUB)
		sift_rs_maint_rel_hold_xact_cb(ev == SUBXACT_EVENT_COMMIT_SUB ? 2 : 3, mySub, parSub);
}
static void drain_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_maint_drain_exit_cb(); }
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

SiftStatus sift_pg_maint_is_index(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftMaintOps *) p_0)->is_index(p_1)); }
SiftStatus sift_pg_maint_store_immutable_extents(void *p_0, void *p_1, int64 *i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_store_immutable_extents(p_0, p_1, (int *) i_1)); }
SiftStatus sift_pg_maint_promote_next(void *p_0, void *p_1, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) ((const SiftMaintOps *) p_0)->promote_next(p_1, (*u_0) != 0, u_1)); }
SiftStatus sift_pg_maint_merge_next(void *p_0, void *p_1, int64 i_2, uint64 *u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) ((const SiftMaintOps *) p_0)
							   ->merge_next(p_1, (*u_0) != 0, (SiftMergeGoal) i_2, u_1 != 0, u_2));
}
SiftStatus sift_pg_maint_seal(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftMaintOps *) p_0)->seal(p_1, (*u_0) != 0)); }
SiftStatus sift_pg_maint_worker_register(void *p_0, void *p_1, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_worker_register((SiftWorkerKind) i_1,
												p_0 ? (const char *) p_0 : sift_worker_subject(p_1),
												ObjectIdGetDatum((Oid) (*u_0))));
}
SiftStatus sift_pg_maint_index_out(void *p_0, uint64 *u_0, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_index_out(p_0, (uint32) u_2)); }
SiftStatus sift_pg_maint_dir_read(void *p_0, void **p_1, void **p_2, int64 *i_1, int64 *i_2, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftDirSnapshot *snap = sift_dir_read(p_0);
		(*p_1) = snap;
		(*i_1) = snap->nsegs;
		(*p_2) = snap->segs;
		(*i_2) = sift_dir_cap(&snap->meta);
		(*u_0) = snap->meta.flags;
		(*u_1) = (uint64) snap->meta.maint_requested_at;
	); }
SiftStatus sift_pg_maint_lock_page(void *p_0, int64 i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (u_0 != 0)
			LockPage(p_0, SIFT_MAINT_LOCK_BLKNO, (LOCKMODE) i_1);
		else if (!ConditionalLockPage(p_0, SIFT_MAINT_LOCK_BLKNO, (LOCKMODE) i_1)) {
			(*u_1) = 0;
			goto done;
		}
		AcceptInvalidationMessages();
		(*u_1) = 1;
		done: ;
	); }
SiftStatus sift_pg_maint_claim(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		claim(p_0, u_0, true);
		unclaim(p_0, u_0);
	); }
SiftStatus sift_pg_maint_progress_begin(void *p_0, void *p_1, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (i_1 >= 0)
			(*u_0) = sift_progress_begin(p_0, (SiftJob) i_1);
		sift_progress_phase(p_0, p_1);
	); }
SiftStatus sift_pg_maint_rewrite_due(void *p_0, void *p_1, void **p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		const char *why = ops->rewrite_due(p_1);
		(*p_2) = (void *) why;
		(*u_0) = why != NULL && (ops->rewrite_all == NULL || ops->rewrite_all(why));
	); }
SiftStatus sift_pg_maint_log_maint(void *p_0, void *p_1, int64 i_1, int64 i_2, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_log_maint(
		p_0,
		u_0 != 0 ? psprintf(u_1 != 0 ? "rewrote (%s) the segments of" : "promoted (%s) the write buffer of",
							(const char *) p_1)
				 : (const char *) p_1,
		i_1, i_2, (int64) u_2));
}
SiftStatus sift_pg_maint_dir_part_replace(void *p_0, void *p_1, int64 i_1, int64 i_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintSwitch *sw = p_0;
		if (sw->part_n > 0)
			sift_dir_part_replace(sw->old, sw->nold, &((SiftDirectoryData *) p_1)->segs[i_1 + sw->part_first], sw->part_n, sw->part_lo);
		else
			sift_dir_part_inherit(sw->old, sw->nold, &((SiftDirectoryData *) p_1)->segs[i_1], (int) i_2);
	); }
SiftStatus sift_pg_maint_switching(void *p_0, void *p_1, void *p_2, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		{
			if (ops && ops->switching)
				ops->switching(p_1, p_2, (int) i_1);
		}
	); }
SiftStatus sift_pg_maint_dir_publish(void *p_1, void *p_2, void *p_3, void *p_4, int64 i_1, int64 i_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dir_publish(p_1,
								   &(SiftDirChange){.fn = sift_maint_switch_segments,
													.arg = p_2,
													.release = p_3,
													.nrelease = (int) i_1,
													.nadd = (int) i_2,
													.extra = InvalidBuffer},
								   p_4));
}
SiftStatus sift_pg_maint_switched(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		{
			if (ops && ops->switched)
				ops->switched(p_1);
		}
	); }
SiftStatus sift_pg_maint_log_stall(void *p_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_log_stall(p_0, i_1)); }
SiftStatus sift_pg_maint_worker_ok(void *p_0, int64 i_1, int64 i_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_worker_ok(p_0, (SiftJob) i_1, i_2)); }
SiftStatus sift_pg_maint_meta_update(void *p_0, int64 *i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_meta_update(p_0, stamp_req_cb, i_1)); }
SiftStatus sift_pg_maint_worker_nap(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_worker_nap((long) i_1)); }
SiftStatus sift_pg_maint_sift_worker_step(void *p_0, int64 i_1, uint64 *u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = ((SiftWorkerStep) p_0) ((Oid) u_2, i_1, u_3 != 0)); }
SiftStatus sift_pg_maint_rel_missing(void **p_0, int64 i_1, int64 i_2, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			heap = IndexGetRelation((Oid) u_0, true);
		Relation	idx;
		SIFT_POINT("sift-maint-before-table-lock");
		if (OidIsValid(heap))
			LockRelationOid(heap, (LOCKMODE) i_1);
		SIFT_POINT("sift-maint-after-table-lock");
		idx = try_index_open((Oid) u_0, (LOCKMODE) i_2);
		if (idx == NULL && u_1 == 0)
			sift_rel_missing((Oid) u_0);
		(*p_0) = idx;
		(*u_2) = idx != NULL && idx->rd_index->indrelid != heap;
		if ((*u_2))
			index_close(idx, (LOCKMODE) i_2);
	); }
SiftStatus sift_pg_maint_refuse_partitioned_index(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_0;
		sift_refuse_partitioned_index(idx->rd_rel->relkind == RELKIND_PARTITIONED_INDEX, RelationGetRelationName(idx));
		sift_inspect_require_ready(idx);
		if (u_0 != 0)
			sift_check_maintain(RelationGetRelid(idx));
	); }
SiftStatus sift_pg_maint_set_locktag_advisory(int64 i_1, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		LOCKTAG		tag;
		SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F9, (Oid) u_0, (SiftWorkerKind) i_1 == SIFT_WK_BM25_MAINT ? 4 : 3);
		if (u_1 == 0) {
			(*u_2) = LockAcquire(&tag, ExclusiveLock, true, true) == LOCKACQUIRE_NOT_AVAIL;
			if (!(*u_2))
				LockRelease(&tag, ExclusiveLock, true);
		} else if (u_1 == 1) {
			stay_held = tag;
			(*u_2) = LockAcquire(&stay_held, ExclusiveLock, true, true) != LOCKACQUIRE_NOT_AVAIL;
		} else
			LockRelease(&stay_held, ExclusiveLock, true);
	); }
SiftStatus sift_pg_maint_quarantine_run(void *p_0, void *p_1, int64 i_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_quarantine_run(p_0, SIFT_SKIP_VACUUM,
											   i_1 == 0	  ? sift_rs_maint_bulkdelete_cb
											   : i_1 == 1 ? sift_rs_maint_vaccleanup_cb
														  : sift_rs_maint_owed_space_cb,
											   p_1));
}
SiftStatus sift_pg_maint_index_known_out(void *p_0, void *p_1, int64 i_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BulkDeleteCtx *bd = p_0;
		const SiftMaintOps *ops = bd->ops;
		SiftDirSnapshot *snap = p_1;
		int			idx = (int) i_1;
		{
			SIFT_BULKDELETE_GATE();
			(*u_1) = sift_index_known_out(bd->info->index);
			if (!(*u_1)) {
				if (snap->segs[idx].kind == SIFT_SEG_IMMUTABLE)
					ops->bulkdelete_immutable(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
				else
					ops->bulkdelete_wbuf(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
				SIFT_CLEAR_TEST_POINT();
			}
		}
	); }
SiftStatus sift_pg_maint_bulkdelete_tomb(void *p_0, void *p_1, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BulkDeleteCtx *bd = p_0;
		const SiftMaintOps *ops = bd->ops;
		SiftDirSnapshot *snap = p_1;
		int			idx = (int) i_1;
		if (ops->bulkdelete_tomb)
			ops->bulkdelete_tomb(bd->info->index, &snap->segs[idx], bd_caller_cb, bd, bd->stats);
	); }
SiftStatus sift_pg_maint_dir_update(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dir_update(p_0, &(SiftDirChange) {.extra = InvalidBuffer})); }
SiftStatus sift_pg_maint_ereport(int64 i_2, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport((int) i_2 == INFO ? INFO : DEBUG1, (errmsg("sift: VACUUM stopped at sift.vacuum_rewrite_limit after rewriting " UINT64_FORMAT " bytes", u_1), errdetail("The parts left wait for the next pass.")))); }
SiftStatus sift_pg_maint_mem_allocset_create(void *p_0, void **p_1, void *p_2, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = i_1 == 0 ? (void *) sift_mem_allocset_create(p_0, p_2) : (void *) MemoryContextSwitchTo(p_0)); }
SiftStatus sift_pg_maint_relation_get_number_of_blocks(void *p_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = RelationGetNumberOfBlocks(p_0)); }
SiftStatus sift_pg_maint_mem_init_sub(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_init_sub(p_0, "index_vacuum", p_1, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1))); }
SiftStatus sift_pg_maint_mem_assert_within(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_assert_within(p_0)); }
SiftStatus sift_pg_maint_vacuum_seal(void *p_0, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;

		Relation	idx = p_2;
		if (ops->vacuum_seal)
			ops->vacuum_seal(idx);
	); }
SiftStatus sift_pg_maint_vacuum_log(void *p_0, void *p_1, void *p_2, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		IndexVacuumInfo *info = p_1;
		Relation	idx = p_2;
		{
			if (ops->vacuum_log)
				ops->vacuum_log(info);
			if (u_1 != 0 && ops->vacuum_skipped)
				ops->vacuum_skipped(idx, info->heaprel);
			if (ops->vacuum_heap)
				ops->vacuum_heap(idx, info->heaprel);
			if (ops->vacuum_net)
				ops->vacuum_net(idx);
		}
	); }
SiftStatus sift_pg_maint_sift_test_gate(void *p_0, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;

		Relation	idx = p_2;
		{
			SIFT_TEST_GATE(sift_test_cleanup_gate, 2);
			if (ops->vacuum_refresh)
				ops->vacuum_refresh(idx);
		}
	); }
SiftStatus sift_pg_maint_recycle(void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_2;
		{
			sift_recycle(idx);
			sift_maint_orphan_sweep(idx);
		}
	); }
SiftStatus sift_pg_maint_vacuum_owes(void *p_0, void *p_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		IndexVacuumInfo *info = p_1;

		(*u_1) = sift_vacuum_owes(info, owed_space_cb, ops);
	); }
SiftStatus sift_pg_maint_vacuum_done(void *p_0, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;

		Relation	idx = p_2;
		if (ops->vacuum_done)
			ops->vacuum_done(idx);
	); }
SiftStatus sift_pg_maint_maint_buffer_above_shrink(void *p_0, void *p_2, int64 i_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;

		Relation	idx = p_2;
		{
			if (ops->vacuum_rotate && sift_maint_buffer_above_shrink(idx)) {
				ops->vacuum_rotate(idx);
				promote_locked(ops, idx, false, false);
			}
			(*u_1) = sift_maint_shrink(idx, (int) i_1);
		}
	); }
SiftStatus sift_pg_maint_vacuum_truncate(void *p_0, void *p_2, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;

		Relation	idx = p_2;
		(*u_1) = ops->vacuum_truncate != NULL && ops->vacuum_truncate(idx);
	); }
SiftStatus sift_pg_maint_maint_space_rounds(void *p_2, int64 i_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_2;
		sift_maint_space_rounds(idx, NULL, (int) i_1, u_1);
	); }
SiftStatus sift_pg_maint_maint_space_budget(void *p_2, int64 i_1, int64 i_2, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_2;
		(*u_1) = i_2 == 0 ? sift_maint_space_budget(idx, NULL, (int) i_1, 0) : sift_maint_cut_released(idx, (int) i_1);
	); }
SiftStatus sift_pg_maint_maint_report_fallback(void *p_2, int64 i_1, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_2;
		sift_maint_report_fallback(idx, (int) i_1, u_1, (BlockNumber) u_2);
	); }
SiftStatus sift_pg_maint_test_wait(SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		if (sift_test_stay_gate) {
						SetCurrentStatementStartTimestamp();
						StartTransactionCommand();
						sift_test_wait(12);
						CommitTransactionCommand();
					}
#endif
	); }
SiftStatus sift_pg_maint_am_oid_is_derived(void *p_0, int64 i_1, int64 i_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		if (sift_test_phase_gate && sift_am_oid_is_derived(((Relation) p_0)->rd_rel->relam)) {
						elog(LOG, "sift test: derived delay=%d wal=%d memory=%d", (int) i_1, (int) i_2, sift_mem_maint_kb());
						sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_WORKER);
					}
#endif
	); }
SiftStatus sift_pg_maint_elog(SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		elog(LOG, "sift test: throttle nap");
#endif
	); }
SiftStatus sift_pg_maint_test_phase_wait(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		if (sift_test_phase_gate) {
						if (u_1 != 0)
							sift_test_phase_wait(SIFT_F2_GATE_SCOPE);
						sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_PART);
					}
#endif
	); }
SiftStatus sift_pg_maint_elog_2_5(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		elog(DEBUG1, "sift test: autovacuum step peak aux_workers=%d", (int) i_1);
#endif
	); }
SiftStatus sift_pg_maint_test_maint_snapshot_gate(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_test_maint_snapshot_gate((SiftMaintKind) i_1);
#endif
	); }
SiftStatus sift_pg_maint_elog_2_5_2(int64 i_1, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		elog(DEBUG1, "sift derived claim=%u wal=" UINT64_FORMAT " yielded=%d", (Oid) u_1, u_2, (int) i_1);
#endif
	); }
SiftStatus sift_pg_maint_dsm_try(void *p_1, uint64 *u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_dsm_try(p_1, (Size) (*u_0), u_1 == 0 ? pacer_tel_init_cb : table_init_cb)); }
SiftStatus sift_pg_maint_mem_budget_bytes(int64 i_1, int64 i_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, (int) i_1, (int) i_2)); }
SiftStatus sift_pg_maint_horizon(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = U64FromFullTransactionId(sift_horizon(p_0))); }
SiftStatus sift_pg_maint_u64from_full_transaction_id(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(
					  ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL))));
}
SiftStatus sift_pg_maint_get_latest_snapshot(int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) (i_1 == 0 ? GetLatestSnapshot() : (ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot()))); }
SiftStatus sift_pg_maint_relation_get_relid(void *p_0, int64 *i_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			tbl = ((Relation) p_0)->rd_index ? ((Relation) p_0)->rd_index->indrelid : RelationGetRelid((Relation) p_0);
		HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(tbl));
		(*u_0) = HeapTupleIsValid(tup);
		if ((*u_0)) {
			(*u_1) = XidFromFullTransactionId(ReadNextFullTransactionId());
			(*u_2) = ((Form_pg_class) GETSTRUCT(tup))->relfrozenxid;
			(*i_1) = autovacuum_freeze_max_age;
			ReleaseSysCache(tup);
		}
	); }
SiftStatus sift_pg_maint_cache_create_context(SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(sift_cache_create_context("sift cache maintenance ring"));
		sift_maint_ring = GetAccessStrategy(BAS_VACUUM);
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_maint_process_config_file(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ConfigReloadPending = false;
		ProcessConfigFile(PGC_SIGHUP);
		if (u_1 != 0 && AmAutoVacuumWorkerProcess())
			VacuumUpdateCosts();
	); }
SiftStatus sift_pg_maint_wait(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_wait(SIFT_WAIT_MAINT_PACE, i_1)); }
SiftStatus sift_pg_maint_shm_register_before_exit(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_shm_register_before_exit(i_1 == 0   ? helper_exit_cb
												: i_1 == 1 ? worker_exit_cb
												: i_1 == 2 ? launcher_exit_cb
												: i_1 == 3 ? rel_hold_exit_cb
														   : drain_exit_cb,
												(Datum) 0));
}
SiftStatus sift_pg_maint_xact_callback(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_xact_callback(i_1 == 0 ? owed_xact_cb : rel_hold_xact_cb, NULL);
		if (i_1 != 0)
			sift_subxact_callback(rel_hold_subxact_cb, NULL);
	); }
SiftStatus sift_pg_maint_table_open(void **p_0, void **p_1, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*p_0) = table_open((Oid) u_1, ShareUpdateExclusiveLock);
		(*p_1) = index_open((Oid) u_2, RowExclusiveLock);
		PushActiveSnapshot(GetTransactionSnapshot());
	); }
SiftStatus sift_pg_maint_vac_update_relstats(void *p_0, void *p_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	idx = p_1;
		if (u_1 != 0)
			sift_vac_update_relstats(idx, RelationGetNumberOfBlocks(idx), idx->rd_rel->reltuples, 0, 0, false, InvalidTransactionId, InvalidMultiXactId, NULL, NULL, false);
		PopActiveSnapshot();
		index_close(idx, NoLock);
		table_close(p_0, NoLock);
	); }
SiftStatus sift_pg_maint_sift_damage_other_data(void *p_0, void *p_1, int64 i_1, int64 i_2, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3, uint64 u_4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (i_1 == 0)
			SIFT_DAMAGE_OTHER_DATA(errmsg("%s", (const char *) p_0));
		else if (i_1 == 1)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("%s", (const char *) p_0)));
		else if (i_1 == 2)
			ereport(WARNING, (errmsg("sift: maintenance for (db=%u rel=%u kind=%u) crashed the server %u times; scheduling quarantine", (unsigned) u_1, (unsigned) u_2, (unsigned) u_3, (unsigned) u_4)));
		else if (i_1 == 3)
			ereport(LOG, (errmsg("sift: maintenance crash marker found for (db=%u rel=%u kind=%u), backing off for " INT64_FORMAT " ms (crash %u/3)", (unsigned) u_1, (unsigned) u_2, (unsigned) u_3, i_2, (unsigned) u_4)));
		else if (i_1 == 4)
			ereport(LOG, (errmsg("sift: maintenance worker build %s differs from scheduler build %.15s", (const char *) p_0, (const char *) p_1), errhint("Restart PostgreSQL to load the same pg_sift library in all processes.")));
		else if (i_1 == 5)
			ereport(u_0 != 0 ? LOG : DEBUG1, (errmsg("sift maintenance pacer defers background space and structural work (%u client backends running, a step of the worker sleeps %u ms)", (uint32) u_1, (uint32) u_2)));
		else if (i_1 == 6)
			elog(DEBUG1, "sift maintenance worker rss trim: before=" UINT64_FORMAT " after=" UINT64_FORMAT " released=" UINT64_FORMAT " budget=" UINT64_FORMAT, u_0, u_1, u_2, u_3);
		else
			elog(DEBUG1, "%s", (const char *) p_0);
	); }
SiftStatus sift_pg_maint_wait_event(int64 i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ev = WaitLatch(MyLatch, i_1 < 0 ? (WL_LATCH_SET | WL_EXIT_ON_PM_DEATH) : (WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH), (long) i_1, sift_wait_event(SIFT_WAIT_NAP));
		if (u_0 != 0)
			ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
		(*u_1) = (ev & WL_TIMEOUT) != 0;
	); }
SiftStatus sift_pg_maint_dsm_code_id(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS, .bgw_start_time = BgWorkerStart_RecoveryFinished, .bgw_restart_time = 10};
					if (u_0 != 0) {
						bw.bgw_flags |= BGWORKER_BACKEND_DATABASE_CONNECTION;
#ifdef BGWORKER_INTERRUPTIBLE
						bw.bgw_flags |= BGWORKER_INTERRUPTIBLE;
#endif
						bw.bgw_restart_time = BGW_NEVER_RESTART;
						bw.bgw_main_arg = ObjectIdGetDatum((Oid) u_1);
						if (p_3 != NULL)
							memcpy(bw.bgw_extra, p_3, sizeof(SiftMaintTicket));
						strlcpy(bw.bgw_extra + SIFT_BGW_BUILD_OFFSET, sift_dsm_code_id(), SIFT_DSM_CODE_ID_BYTES);
					}
					snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
					snprintf(bw.bgw_function_name, BGW_MAXLEN, "%s", (const char *) p_0);
					snprintf(bw.bgw_name, BGW_MAXLEN, "%s", (const char *) p_1);
					strlcpy(bw.bgw_type, (const char *) p_2, BGW_MAXLEN);
					if (u_0 != 0)
						(*u_2) = RegisterDynamicBackgroundWorker(&bw, NULL);
					else
						RegisterBackgroundWorker(&bw);
	); }
SiftStatus sift_pg_maint_pqsignal(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		pqsignal(SIGTERM, i_1 == 0 ? worker_term_sig : die);
		pqsignal(SIGHUP, SignalHandlerForConfigReload);
		BackgroundWorkerUnblockSignals();
	); }
SiftStatus sift_pg_maint_shm_exit_after_connect(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ErrorContextCallback ce = {.previous = error_context_stack, .callback = worker_conn_err_cb};
		error_context_stack = &ce;
		BackgroundWorkerInitializeConnectionByOid((Oid) u_1, InvalidOid, 0);
		error_context_stack = ce.previous;
		sift_shm_exit_after_connect();
	); }
SiftStatus sift_pg_maint_shm_exit_after_connect_4_2(SiftErrBuf *err) { SIFT_LEAF_TRY(
		BackgroundWorkerInitializeConnection(NULL, NULL, 0);
		sift_shm_exit_after_connect();
	); }
SiftStatus sift_pg_maint_set_current_statement_start_timestamp(SiftErrBuf *err) { SIFT_LEAF_TRY(
		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
	); }
SiftStatus sift_pg_maint_commit_transaction_command(SiftErrBuf *err) { SIFT_LEAF_TRY(CommitTransactionCommand()); }
SiftStatus sift_pg_maint_push_active_snapshot(SiftErrBuf *err) { SIFT_LEAF_TRY(PushActiveSnapshot(GetTransactionSnapshot())); }
SiftStatus sift_pg_maint_pop_active_snapshot(SiftErrBuf *err) { SIFT_LEAF_TRY(PopActiveSnapshot()); }
SiftStatus sift_pg_maint_maint_storage_failed(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_maint_storage_failed(p_0, p_1)); }
SiftStatus sift_pg_maint_relation_close(void *p_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(relation_close(p_0, (LOCKMODE) i_1)); }
SiftStatus sift_pg_maint_index_close(void *p_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close(p_0, (LOCKMODE) i_1)); }
SiftStatus sift_pg_maint_require_writable(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_require_writable(p_0)); }
SiftStatus sift_pg_maint_derived_step(uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_derived_step((Oid) u_2)); }
SiftStatus sift_pg_maint_derived_reclaim(void *p_0, void *p_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_derived_reclaim(p_0, p_1)); }
SiftStatus sift_pg_maint_maint_storage_step(void *p_0, void *p_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_maint_storage_step(p_0, p_1)); }
SiftStatus sift_pg_maint_try_relation_open(uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (uintptr_t) try_relation_open((Oid) u_2, NoLock)); }
SiftStatus sift_pg_maint_rel_must_exist(uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (uintptr_t) relation_open(sift_rel_must_exist((Oid) u_2), AccessShareLock)); }
SiftStatus sift_pg_maint_maintain_f2(void *p_0, int64 *i_1, int64 *i_2, uint64 *u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_maintain_f2((Oid) u_2, p_0, u_3 != 0, (int32 *) i_1, (int32 *) i_2)); }
SiftStatus sift_pg_maint_merge_locked(void *p_0, void *p_1, uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (uint64) ((const SiftMaintOps *) p_0)->merge_locked(p_1, u_2 != 0)); }
SiftStatus sift_pg_maint_meta_peek_format(void *p_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_meta_peek_format(p_0).major); }
SiftStatus sift_pg_maint_sift_maint_step_fn(void *p_0, void *p_1, void *p_2, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = ((SiftMaintStepFn) p_0) (p_1, p_2)); }
SiftStatus sift_pg_maint_guc_malloc(uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (uintptr_t) guc_malloc(LOG, (Size) u_2)); }
SiftStatus sift_pg_maint_strcmp(uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (strcmp(GetConfigOptionResetString("sift.async_maintenance"), "off") == 0)); }
SiftStatus sift_pg_maint_prev_utility(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		void	  **u = p_0;
		(prev_utility ? prev_utility : standard_ProcessUtility) (u[0], u[1], u[2] != NULL, (ProcessUtilityContext) (uintptr_t) u[3], u[4], u[5], u[6], u[7]);
	); }
SiftStatus sift_pg_maint_prev_utility_4_3(SiftErrBuf *err) { SIFT_LEAF_TRY(
		prev_utility = ProcessUtility_hook;
		ProcessUtility_hook = drain_utility_hook;
	); }
SiftStatus sift_pg_maint_maint_run(void *p_0, void *p_1, int64 *i_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = CurrentMemoryContext;
		{
			int volatile n = 0;
			PG_TRY();
			{
				n = sift_maint_run(p_0, &sift_maint_server_host, (Oid) u_1, 16, sift_rs_maint_paced_step, NULL, p_1);
			}
			PG_CATCH();
			{
				ErrorData  *ed;
				MemoryContextSwitchTo(cx);
				ed = CopyErrorData();
				recover_err(cx);
				sift_rs_maint_run_catch_cb(p_0, ed);
				FreeErrorData(ed);
			}
			PG_END_TRY();
			(*i_1) = n;
		}
	); }
SiftStatus sift_pg_maint_maint_step_failed(void *p_0, void *p_1, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = CurrentMemoryContext;
		{
			PG_TRY();
			{
				if (i_1 == 0)
					sift_maint_step_failed(p_0, p_1);
				else
					sift_maint_rescan_db();
			}
			PG_CATCH();
			{
				recover_err(cx);
			}
			PG_END_TRY();
		}
	); }
static void maint_run_guarded(void *p_0, int64 i_1, uint64 u_1, uint64 u_2, uint64 u_3, uint64 u_4) {
		{
			HOLD_INTERRUPTS();
			SIFT_PG_TRY_QUIET();
			{
				if (i_1 == 0)
					sift_maint_wake_here();
				else {
					if (u_1 != 0)
						sift_maint_rel_purge_vacuum(p_0, (Oid) u_2, (Oid) u_3, u_4);
					sift_maint_rel_release(p_0, &sift_maint_server_host, (Oid) u_2, (Oid) u_3);
				}
			}
			SIFT_PG_CATCH_QUIET();
			{
				FlushErrorState();
			}
			SIFT_PG_END_TRY_QUIET();
			RESUME_INTERRUPTS();
		}
}
SiftStatus sift_pg_maint_maint_wake_here(void *p_0, int64 i_1, uint64 u_1, uint64 u_2, uint64 u_3, uint64 u_4, SiftErrBuf *err) { SIFT_LEAF_TRY(maint_run_guarded(p_0, i_1, u_1, u_2, u_3, u_4)); }

/* check-memory: allow-allocs planner/keymap/cohort leaf allocations follow query/plan lifetime */
extern uint64 sift_pg_plan_read_datum_get_bool(const void *p0, const void *p1);
uint64 sift_pg_plan_read_datum_get_bool(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const Const *c = p0;
	uint64 v = c->constisnull			 ? 0
			   : c->consttype == BOOLOID ? (uint64) DatumGetBool(c->constvalue)
			   : c->consttype == INT2OID ? (uint64) (int64) DatumGetInt16(c->constvalue)
			   : (c->consttype == INT4OID || c->consttype == DATEOID)
				   ? (uint64) (int64) DatumGetInt32(c->constvalue)
			   : (c->consttype == INT8OID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
				   ? (uint64) DatumGetInt64(c->constvalue)
			   : c->consttype == FLOAT8OID ? (uint64) c->constvalue
										   : 0;
	memcpy(o, (uint64[4]) {c->constisnull, c->consttype, (uint64) c->constvalue, v}, 32);
	return 1;
}
uint64 sift_pg_plan_read_funcid(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {((const FuncExpr *) p0)->funcid, ((const FuncExpr *) p0)->funcresulttype, ((const FuncExpr *) p0)->funcretset, ((const FuncExpr *) p0)->inputcollid, (uintptr_t) ((const FuncExpr *) p0)->args}, 40);
	return 1;
}
uint64 sift_pg_plan_read_opno(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[4]) {((const OpExpr *) p0)->opno, ((const OpExpr *) p0)->opfuncid, ((const OpExpr *) p0)->opresulttype, (uintptr_t) ((const OpExpr *) p0)->args}, 32);
	return 1;
}
uint64 sift_pg_plan_read_varno(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[6]){((const Var *) p0)->varno, (uint64) (int64) ((const Var *) p0)->varattno,
					   ((const Var *) p0)->varlevelsup, ((const Var *) p0)->vartype,
					   (uint64) (int64) ((const Var *) p0)->vartypmod, ((const Var *) p0)->varcollid},
		   48);
	return 1;
}
uint64 sift_pg_plan_read_paramtype(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {((const Param *) p0)->paramtype, ((const Param *) p0)->paramkind, ((const Param *) p0)->paramid}, 24);
	return 1;
}
uint64 sift_pg_plan_read_arg_2_5(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[2]) {(uintptr_t) ((const NullTest *) p0)->arg, ((const NullTest *) p0)->nulltesttype == IS_NULL}, 16);
	return 1;
}
uint64 sift_pg_plan_read_boolop(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[2]) {((const BoolExpr *) p0)->boolop, (uintptr_t) ((const BoolExpr *) p0)->args}, 16);
	return 1;
}
uint64 sift_pg_plan_read_aggdistinct(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {((const Aggref *) p0)->aggdistinct != NIL, (uintptr_t) ((const Aggref *) p0)->args, ((const Aggref *) p0)->aggtype, ((const Aggref *) p0)->aggstar, ((const Aggref *) p0)->aggfnoid}, 40);
	return 1;
}
uint64 sift_pg_plan_read_args(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[4]) {(uintptr_t) ((const ScalarArrayOpExpr *) p0)->args, ((const ScalarArrayOpExpr *) p0)->opno, ((const ScalarArrayOpExpr *) p0)->useOr, ((const ScalarArrayOpExpr *) p0)->inputcollid}, 32);
	return 1;
}
uint64 sift_pg_plan_read_sub_link_type(const void *p0) { return ((const SubLink *) p0)->subLinkType == ANY_SUBLINK || ((const SubLink *) p0)->subLinkType == EXISTS_SUBLINK; }
uint64 sift_pg_plan_read_maxalign_3_0(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
	dsm->magic = SIFT_JPAR_MAGIC;
	BarrierInit(&dsm->build_barrier, 0);
	dsm->buf_cap = o[0];
	dsm->nparticipants = (uint32) o[1];
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_compare_exchange_u32(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	uint32		exp = 0;
	return pg_atomic_compare_exchange_u32(&dsm->build_claimed, &exp, 1);
}
uint64 sift_pg_plan_read_pg_write_barrier(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->error_flag, 1);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_read_u32(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	return pg_atomic_read_u32(&dsm->error_flag) != 0;
}
uint64 sift_pg_plan_read_pg_write_barrier_3_4(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->shared_ready, (p1 != NULL) ? 1 : 0);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_read_barrier(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_read_barrier();
	return pg_atomic_read_u32(&dsm->shared_ready) != 0;
}
uint64 sift_pg_plan_read_maxalign_3_6(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	memcpy(o,
		   (uint64[10]){dsm->nparticipants, dsm->buf_cap, dsm->buf_used, dsm->rec_count, (uintptr_t) &dsm->buf_used,
						(uintptr_t) &dsm->rec_count, (uintptr_t) &dsm->build_rows.value,
						(uintptr_t) &dsm->peak_bytes.value, (uintptr_t) &dsm->partitions.value,
						MAXALIGN(sizeof(SiftJoinParDsm))},
		   80);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_fetch_add_u32(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_atomic_fetch_add_u32(&dsm->participants, 1);
	pg_atomic_fetch_add_u64(&dsm->probe_rows, ((const SiftGraceStats *) p1)->probe_rows);
	pg_atomic_fetch_add_u64(&dsm->spilled_bytes, ((const SiftGraceStats *) p1)->spilled_bytes);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_read_u64(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	*(SiftGraceStats *) p1 = (SiftGraceStats){.build_rows = pg_atomic_read_u64(&dsm->build_rows),
											  .probe_rows = pg_atomic_read_u64(&dsm->probe_rows),
											  .spilled_bytes = pg_atomic_read_u64(&dsm->spilled_bytes),
											  .peak_bytes = pg_atomic_read_u64(&dsm->peak_bytes),
											  .partitions = pg_atomic_read_u32(&dsm->partitions)};
	return pg_atomic_read_u32(&dsm->workers);
}
uint64 sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_atomic_fetch_add_u32(&dsm->workers, 1);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_stat_add(const void *p0, const void *p1) {
	sift_stat_add((SiftStat) (uintptr_t) p0, (int64) (uintptr_t) p1);
	return IsParallelWorker();
}
