/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs planner/keymap/cohort leaf allocations follow query/plan lifetime */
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
#include "postgres/pg_plan.h"
#include "postgres/ffi.h"
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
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
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/f1/page.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/callbacks/plan.h"
extern const struct {
	void (*sift_rs_maint_worker_exit_cb)(int code, bool term, int conn_sqlstate);
	void (*sift_rs_maint_launcher_exit_cb)(void);
	void (*sift_rs_maint_run_catch_cb)(const ErrorData *err);
	void (*sift_rs_maint_sched_worker_main)(Oid db);
	void (*sift_rs_maint_sched_launcher_main)(void);
} sift_fn_tbl_19_runtime_loops;
#define sift_rs_maint_worker_exit_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_worker_exit_cb)
#define sift_rs_maint_launcher_exit_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_launcher_exit_cb)
#define sift_rs_maint_run_catch_cb (sift_fn_tbl_19_runtime_loops.sift_rs_maint_run_catch_cb)
#define sift_rs_maint_sched_worker_main (sift_fn_tbl_19_runtime_loops.sift_rs_maint_sched_worker_main)
#define sift_rs_maint_sched_launcher_main (sift_fn_tbl_19_runtime_loops.sift_rs_maint_sched_launcher_main)
typedef struct BulkDeleteCtx {
	const SiftMaintOps *ops;
	IndexVacuumInfo *info;
	IndexBulkDeleteResult *stats;
	IndexBulkDeleteCallback callback;
	void	   *callback_state;
	ResourceOwner caller;
} BulkDeleteCtx;
BufferAccessStrategy sift_maint_ring;
uint32		sift_pacer_fg_ops = 15;
extern int	sift_max_derived_workers;
int			sift_max_derived_workers = 1;
#ifdef SIFT_TESTING
int			sift_test_merge_max_kb = 0;
int			sift_test_room_segments = 0;
bool		sift_test_no_heap_positions = false;
int64		sift_maint_wait_max_us = 0;
bool		sift_test_cut_with_standby = false;
extern char *sift_test_maint_crash;
char	   *sift_test_maint_crash = "";
#define sift_test_maint_snapshot_gate ((void (*)(SiftMaintKind kind)) sift_vtbl_runtime_host_pg_testing[16])
#endif
static ProcessUtility_hook_type prev_utility;
static volatile sig_atomic_t worker_terminated;
static int	worker_connect_sqlstate;
static LOCKTAG stay_held;
#define sift_rs_maint_startup_rescan_main ((void (*)(void)) sift_vtbl_runtime_host_pg[66])
#define sift_rs_maint_switch_segments_cb ((void (*)(SiftMetaPageData *meta, SiftDirectoryData *dir, void *arg)) sift_vtbl_runtime_host_pg[67])
#define sift_rs_maint_bulkdelete_cb ((void (*)(void *arg)) sift_vtbl_runtime_host_pg[55])
#define sift_rs_maint_vaccleanup_cb ((void (*)(void *arg)) sift_vtbl_runtime_host_pg[70])
#define sift_rs_maint_owed_space_cb ((void (*)(void *arg)) sift_vtbl_runtime_host_pg[60])
#define sift_rs_maint_owed_xact_cb ((void (*)(int event)) sift_vtbl_runtime_host_pg[61])
#define sift_rs_maint_pacer_tel_init_cb ((void (*)(void *ptr)) sift_vtbl_runtime_host_pg[63])
#define sift_rs_maint_helper_exit_cb ((void (*)(void)) sift_vtbl_runtime_host_pg[58])
#define sift_rs_maint_rel_hold_xact_cb ((void (*)(int kind, SubTransactionId my_sub, SubTransactionId parent_sub)) sift_vtbl_runtime_host_pg[64])
#define sift_rs_maint_drain_exit_cb ((void (*)(void)) sift_vtbl_runtime_host_pg[56])
#define sift_rs_maint_drain_utility_cb ((void (*)(void *uargs)) sift_vtbl_runtime_host_pg[57])
#define sift_rs_maint_serve ((int (*)(Oid db, bool *yielded)) sift_vtbl_runtime_host_pg[62])
#define sift_rs_maint_release_hold ((void (*)(bool settled, Oid db, Oid rel, uint64 seq)) sift_vtbl_runtime_host_pg[68])
PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg) {
	sift_rs_maint_sched_worker_main(DatumGetObjectId(main_arg));
}
PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg pg_attribute_unused()) { sift_rs_maint_sched_launcher_main(); }
PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg pg_attribute_unused()) { sift_rs_maint_startup_rescan_main(); }
void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra pg_attribute_unused(), void *arg) { sift_rs_maint_switch_segments_cb(meta, dir, arg); }
static bool bd_caller_cb(ItemPointer tid, void *state) {
	BulkDeleteCtx *bd = state;
	ResourceOwner saved = CurrentResourceOwner;
	bool		dead;
	CurrentResourceOwner = bd->caller;
	dead = bd->callback(tid, bd->callback_state);
	CurrentResourceOwner = saved;
	return dead;
}
static void owed_xact_cb(XactEvent event, void *arg pg_attribute_unused()) { sift_rs_maint_owed_xact_cb((int) event); }
static void pacer_tel_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_maint_pacer_tel_init_cb(ptr); }
static void rel_hold_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PREPARE)
		sift_rs_maint_rel_hold_xact_cb(ev == XACT_EVENT_COMMIT ? 1 : 0, InvalidSubTransactionId, InvalidSubTransactionId);
}
static void rel_hold_subxact_cb(SubXactEvent ev, SubTransactionId mySub, SubTransactionId parSub, void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_COMMIT_SUB || ev == SUBXACT_EVENT_ABORT_SUB)
		sift_rs_maint_rel_hold_xact_cb(ev == SUBXACT_EVENT_COMMIT_SUB ? 2 : 3, mySub, parSub);
}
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
static void drain_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_maint_drain_exit_cb(); }
/* The statements sift_pg_maint_cast_node acts on. Every other one, as the EXECUTE of a plain lookup, passes on without an error guard. */
static bool drain_watches(const Node *stmt) {
	if (IsA(stmt, RenameStmt))
		return ((const RenameStmt *) stmt)->renameType == OBJECT_SCHEMA || ((const RenameStmt *) stmt)->renameType == OBJECT_DATABASE;
	if (IsA(stmt, TransactionStmt))
		return ((const TransactionStmt *) stmt)->kind == TRANS_STMT_COMMIT_PREPARED;
	if (IsA(stmt, DropStmt))
		return ((const DropStmt *) stmt)->removeType == OBJECT_EXTENSION;
	return IsA(stmt, DropdbStmt) || IsA(stmt, CreatedbStmt) || IsA(stmt, AlterDatabaseStmt);
}
static void drain_utility_hook(PlannedStmt *pstmt, const char *queryString, bool readOnlyTree, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *queryEnv, DestReceiver *dest, QueryCompletion *qc) {
	if (!drain_watches(pstmt->utilityStmt)) {
		(prev_utility ? prev_utility : standard_ProcessUtility) (pstmt, queryString, readOnlyTree, context, params, queryEnv, dest, qc);
		return;
	}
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
SiftStatus sift_pg_maint_promote_next(void *p_0, void *p_1, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) ((const SiftMaintOps *) p_0)->promote_next(p_1, (*u_0) != 0, u_1)); }
SiftStatus sift_pg_maint_merge_next(void *p_0, void *p_1, int64 i_2, uint64 *u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) ((const SiftMaintOps *) p_0)
							   ->merge_next(p_1, (*u_0) != 0, (SiftMergeGoal) i_2, u_1 != 0, u_2));
}
SiftStatus sift_pg_maint_seal(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftMaintOps *) p_0)->seal(p_1, (*u_0) != 0)); }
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
SiftStatus sift_pg_maint_switching(void *p_0, void *p_1, void *p_2, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		{
			if (ops && ops->switching)
				ops->switching(p_1, p_2, (int) i_1);
		}
	); }
SiftStatus sift_pg_maint_switched(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftMaintOps *ops = p_0;
		{
			if (ops && ops->switched)
				ops->switched(p_1);
		}
	); }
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
SiftStatus sift_pg_maint_dsm_try(void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_dsm_try(p_1, (Size) (*u_0), pacer_tel_init_cb)); }
SiftStatus sift_pg_maint_xact_callback(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_xact_callback(i_1 == 0 ? owed_xact_cb : rel_hold_xact_cb, NULL);
		if (i_1 != 0)
			sift_subxact_callback(rel_hold_subxact_cb, NULL);
	); }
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
SiftStatus sift_pg_maint_ereport(int64 i_2, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport((int) i_2 == INFO ? INFO : DEBUG1, (errmsg("sift: VACUUM stopped at sift.vacuum_rewrite_limit after rewriting " UINT64_FORMAT " bytes", u_1), errdetail("The parts left wait for the next pass.")))); }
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
SiftStatus sift_pg_maint_u64from_full_transaction_id(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(
					  ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL))));
}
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
		static BufferAccessStrategy cached_ring;
		if (cached_ring == NULL) {
			MemoryContext old = MemoryContextSwitchTo(sift_cache_create_context("sift cache maintenance ring"));
			cached_ring = GetAccessStrategy(BAS_VACUUM);
			MemoryContextSwitchTo(old);
		}
		if (sift_maint_ring == NULL)
			sift_maint_ring = cached_ring;
	); }
SiftStatus sift_pg_maint_process_config_file(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ConfigReloadPending = false;
		ProcessConfigFile(PGC_SIGHUP);
		if (u_1 != 0 && AmAutoVacuumWorkerProcess())
			VacuumUpdateCosts();
	); }
SiftStatus sift_pg_maint_shm_register_before_exit(int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_shm_register_before_exit(i_1 == 0   ? helper_exit_cb
												: i_1 == 1 ? worker_exit_cb
												: i_1 == 2 ? launcher_exit_cb
												: i_1 == 3 ? rel_hold_exit_cb
														   : drain_exit_cb,
												(Datum) 0));
}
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
SiftStatus sift_pg_maint_set_current_statement_start_timestamp(SiftErrBuf *err) { SIFT_LEAF_TRY(
		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
	); }
SiftStatus sift_pg_maint_derived_step(uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_derived_step((Oid) u_2)); }
SiftStatus sift_pg_maint_derived_reclaim(void *p_0, void *p_1, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = sift_derived_reclaim(p_0, p_1)); }
SiftStatus sift_pg_maint_merge_locked(void *p_0, void *p_1, uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = (uint64) ((const SiftMaintOps *) p_0)->merge_locked(p_1, u_2 != 0)); }
SiftStatus sift_pg_maint_prev_utility(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		void	  **u = p_0;
		(prev_utility ? prev_utility : standard_ProcessUtility) (u[0], u[1], u[2] != NULL, (ProcessUtilityContext) (uintptr_t) u[3], u[4], u[5], u[6], u[7]);
	); }
SiftStatus sift_pg_maint_prev_utility_4_3(SiftErrBuf *err) { SIFT_LEAF_TRY(
		prev_utility = ProcessUtility_hook;
		ProcessUtility_hook = drain_utility_hook;
	); }
SiftStatus sift_pg_maint_maint_run(void *p_1, int64 *i_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = CurrentMemoryContext;
		{
			int volatile n = 0;
			PG_TRY();
			{
				n = sift_rs_maint_serve((Oid) u_1, p_1);
			}
			PG_CATCH();
			{
				ErrorData  *ed;
				MemoryContextSwitchTo(cx);
				ed = CopyErrorData();
				recover_err(cx);
				sift_rs_maint_run_catch_cb(ed);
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
static void maint_run_guarded(int64 i_1, uint64 u_1, uint64 u_2, uint64 u_3, uint64 u_4) { {
			HOLD_INTERRUPTS();
			SIFT_PG_TRY_QUIET();
			{
				if (i_1 == 0)
					sift_maint_wake_here();
				else
					sift_rs_maint_release_hold(u_1 != 0, (Oid) u_2, (Oid) u_3, u_4);
			}
			SIFT_PG_CATCH_QUIET();
			{
				FlushErrorState();
			}
			SIFT_PG_END_TRY_QUIET();
			RESUME_INTERRUPTS();
		}
}
SiftStatus sift_pg_maint_maint_wake_here(int64 i_1, uint64 u_1, uint64 u_2, uint64 u_3, uint64 u_4, SiftErrBuf *err) { SIFT_LEAF_TRY(maint_run_guarded(i_1, u_1, u_2, u_3, u_4)); }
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
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "agg/gen/gen.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/sift.h"
#include "agg/gen/gen.h"
#include "postgres/callbacks/plan.h"
#define AP_UNION_MEMO_N 8
typedef struct ApUnionMemberMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int32		ord;
	int64		key;
	SiftScopeLeg legs[2];
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
	uint32		n;
	int64	   *members;
} ApUnionMemberMemo;
static ApUnionMemberMemo ap_union_memo[AP_UNION_MEMO_N];
static SiftRing ap_union_memo_ring;
static SiftScopeMemoRing ap_union_memo_rg = SIFT_SCOPE_MEMO_RING(ap_union_memo);
static const SiftCacheKind ap_union_memo_kind = SIFT_SCOPE_MEMO_KIND("scope_union_members", &ap_union_memo_rg);
static bool ap_union_memo_reg = false;
typedef struct ApScopeShell
{
	CustomScanState css;
	void	   *rs;
} ApScopeShell;
static void
ap_un_raise_read(const void *arg, int col)
{
	sift_error_throw(((ErrorData *const *) arg)[col]);
}
void *sift_ap_raise_reader(void) { return (void *) ap_un_raise_read; }
static void
ap_recfn_open_body(SiftAggRecFn *f, Datum doc, MemoryContext cx, bool is_members)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Jsonb	   *jb = is_members ? DatumGetJsonbP(doc) : NULL;
	JsonbValue	v;
	if (jb != NULL && JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb))
	{
		f->jb = jb;
		f->jrem = JB_ROOT_COUNT(jb);
		if (f->jrem > 0)
		{
			f->jit = JsonbIteratorInit(&jb->root);
			(void) JsonbIteratorNext(&f->jit, &v, true);
		}
		MemoryContextSwitchTo(old);
		return;
	}
	{
		LOCAL_FCINFO(fcinfo, 1);
		Datum		d;
		f->rsinfo = (ReturnSetInfo) {.type = T_ReturnSetInfo, .econtext = f->econtext, .expectedDesc = f->desc, .allowedModes = (int) SFRM_Materialize, .returnMode = SFRM_ValuePerCall, .isDone = ExprSingleResult};
		f->econtext->ecxt_per_query_memory = cx;
		f->flinfo.fn_mcxt = cx;
		f->flinfo.fn_extra = NULL;
		InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
		fcinfo->args[0] = (NullableDatum) {doc, false};
		d = FunctionCallInvoke(fcinfo);
		if (f->rsinfo.setResult == NULL && f->rsinfo.isDone == ExprMultipleResult)
		{
			Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_mem);
			while (f->rsinfo.isDone == ExprMultipleResult)
			{
				ExecClearTuple(f->slot);
				f->slot->tts_values[0] = d;
				f->slot->tts_isnull[0] = fcinfo->isnull;
				tuplestore_puttupleslot(ts, ExecStoreVirtualTuple(f->slot));
				InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
				fcinfo->args[0] = (NullableDatum) {doc, false};
				d = FunctionCallInvoke(fcinfo);
			}
			f->rsinfo.setResult = ts;
			f->flinfo.fn_extra = NULL;
		}
	}
	MemoryContextSwitchTo(old);
}
static ErrorData *
ap_record_call(SiftAggRecFn *f, Datum value, MemoryContext context, bool open_record, bool ordinal)
{
	ErrorData  *volatile caught = NULL;
	SIFT_PG_TRY_QUIET();
	{
		if (open_record)
			ap_recfn_open_body(f, (Datum) value, (MemoryContext) context, ordinal != 0);
		else
		{
			LOCAL_FCINFO(fcinfo, 1);
			InitFunctionCallInfoData(*fcinfo, &f->vfn, 1, InvalidOid, NULL, NULL);
			fcinfo->args[0] = (NullableDatum) {(Datum) value, false};
			(void) FunctionCallInvoke(fcinfo);
		}
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
			PG_RE_THROW();
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) context);
			caught = CopyErrorData();
			MemoryContextSwitchTo(old);
			FlushErrorState();
			if (open_record)
			{
				f->rsinfo.setResult = NULL;
				f->flinfo.fn_extra = NULL;
				f->jb = NULL;
				f->jit = NULL;
				f->jrem = 0;
			}
		}
	}
	SIFT_PG_END_TRY_QUIET();
	return caught;
}
AP_PG_CALL(
	sift_ap_record_open, (void *record, uint64 value, void *context, int64 ordinal, void *error, SiftErrBuf *err),
	if (!error)
		ap_recfn_open_body(record, value, context, ordinal);
	else {
		ErrorData *caught = ap_record_call(record, value, context, true, ordinal);
		if (caught)
			*(ErrorData **) error = caught;
	})
AP_PG_CALL(sift_ap_record_check, (void *record, uint64 value, void *context, void **out, SiftErrBuf *err),
	*out=ap_record_call(record,value,context,false,false))
AP_PG_CALL(sift_ap_record_input, (void *record, void *text, int64 index, ApRecordInput *out, SiftErrBuf *err),
		   SiftAggRecFn *f = record;
		   ErrorSaveContext es = {.type = T_ErrorSaveContext, .details_wanted = true};
		   Datum value = 0;
		   bool ok = InputFunctionCallSafe(&f->vin[index], text, f->vio[index], -1, (Node *) &es, &value);
		   *out = (ApRecordInput){es.error_data, ok, value})
AP_PG_CALL(sift_ap_record_value, (void *record, uint64 value, ApRecordValue *out, SiftErrBuf *err),
		   SiftAggRecFn *f = record;
		   LOCAL_FCINFO(fcinfo, 2);
		   InitFunctionCallInfoData(*fcinfo, &f->vfn, 2, InvalidOid, NULL, NULL);
		   fcinfo->args[0] = (NullableDatum){value, false};
		   fcinfo->args[1] = (NullableDatum){f->empty_path, false};
		   out->value = FunctionCallInvoke(fcinfo);
		   out->valid = !fcinfo->isnull)
void *
sift_ap_union_memo_slot(int slot)
{
	return &ap_union_memo[slot];
}
static void
ap_union_memo_publish(ApUnionMemberMemo *memo, void **published, MemoryContext *context)
{
	ApUnionMemberMemo *m = memo != NULL ? memo : &ap_union_memo[SIFT_RING_SLOT(ap_union_memo_ring, AP_UNION_MEMO_N)];
	MemoryContext mcx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope union members");
	sift_scope_memo_register(&ap_union_memo_reg, &ap_union_memo_kind);
	*published = sift_scope_memo_publish(&m->memo, mcx) ? m : NULL;
	*context = mcx;
}
/* op 409: Irreducible PlanBridge Exec/Window/Marker leaves */
typedef struct ApWinRunFeed
{
	SiftAggSource *src;
	const SiftAggWindowSpec *spec;
	SiftWinCarry *carry;
	SiftAggBatch b;
} ApWinRunFeed;
struct SiftAggWindowRun
{
	SiftWindowExec *w;
	ApWinRunFeed fd;
};
static bool
ap_win_feed_next(void *p, SiftWinBatch *o)
{
	ApWinRunFeed *fd = p;
	const SiftAggWindowSpec *s = fd->spec;
	if (!fd->src->next(fd->src, &fd->b))
		return false;
	if (fd->carry)
		sift_win_carry_put(fd->carry, &fd->b);
	o->n = fd->b.n;
	o->tag = fd->b.tag;
	o->mask = fd->b.mask;
	for (int i = 0; i < s->win.n_part; i++)
		o->part[i] = &fd->b.col[s->part_slot[i]];
	for (int i = 0; i < s->win.n_ord; i++)
		o->ord[i] = &fd->b.col[s->ord_slot[i]];
	for (int f = 0; f < s->win.n_funcs; f++)
	{
		o->arg[f] = s->arg_slot[f] >= 0 ? &fd->b.col[s->arg_slot[f]] : NULL;
		o->arg2[f] = s->arg2_slot[f] >= 0 ? &fd->b.col[s->arg2_slot[f]] : NULL;
	}
	return true;
}
static void ap_win_feed_skip(void *p, const int64 *k, const bool *n) { ((ApWinRunFeed *) p)->src->skip(((ApWinRunFeed *) p)->src, k, n); }
AP_PG_CALL(sift_ap_window_run, (void *context, const ApWindowInput *input, SiftWinEmit emit, void *arg, void **out, SiftErrBuf *err),
	SiftAggWindowRun *r = MemoryContextAllocAligned(context, sizeof(*r), _Alignof(SiftAggWindowRun), MCXT_ALLOC_ZERO);
	r->fd = (ApWinRunFeed) {.src = input->source, .spec = input->spec, .carry = input->carry};
	r->w = sift_window_create(context, &r->fd.spec->win, (uint64) work_mem * 1024 / 4,
							  ap_win_feed_next, r->fd.src->skip ? ap_win_feed_skip : NULL,
							  &r->fd, emit, arg);
	*out = r;
)
AP_PG_CALL(sift_ap_union_memo_publish, (void *memo, void **published, void **context, SiftErrBuf *err),
		   ap_union_memo_publish(memo, published, (MemoryContext *) context))
AP_PG_CALL(sift_ap_member_pairs_visit, (SiftErrBuf *err),
		   sift_phase_visit(sift_resource_id(scope_members_lookup, member_pairs_visits, count)))
AP_PG_CALL(sift_ap_small_side_visit, (SiftErrBuf *err),
		   sift_phase_visit(sift_resource_id(agg_join_collect, small_side_visits, count)))
AP_PG_CALL(sift_ap_join_explain, (void *es, const void *stats, SiftErrBuf *err),
		   sift_agg_explain(es, stats, sift_simd_level_name(sift_cpu.active), 0, 0))
AP_PG_CALL(sift_ap_parse_input, (PGFunction input, void *text, ApRecordValue *out, SiftErrBuf *err),
	ErrorSaveContext esc = {.type = T_ErrorSaveContext};
	Datum value = 0;
	out->valid = DirectInputFunctionCallSafe(input, (char *) text, InvalidOid, -1, (Node *) &esc, &value);
	out->value = (uint64) value;
)
AP_PG_CALL(sift_ap_pipe_filter, (void *pipe, int (*callback)(void *, int), void *context, void **out, SiftErrBuf *err), *out = sift_agg_pipe_filter_raising(pipe, callback, context))
AP_PG_CALL(sift_ap_session_zone, (void *name, void **out, SiftErrBuf *err), *out = zone_open(name, session_timezone))
