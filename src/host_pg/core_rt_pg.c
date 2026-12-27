#include "host_pg/ffi_pg.h"
#include "executor/instrument.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/acl.h"
#include "utils/timestamp.h"
#include <stdarg.h>
#include "access/nbtxlog.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_control.h"
#include "catalog/pg_depend.h"
#include "commands/defrem.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/planner.h"
#include "postmaster/interrupt.h"
#include "replication/slot.h"
#include "replication/walsender_private.h"
#if PG_VERSION_NUM >= 180000
#include "storage/aio_internal.h"
#endif
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "agg/agg.h"
#include "agg/fuse/fuse.h"
#include "agg/refuse.h"
#include "col/f2/derived/derived.h"
#include "col/f2/vacuum/run.h"
#include "core/build_guard.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/depend.h"
#include "core/explain.h"
#include "core/extlock.h"
#include "core/f1/store/int.h"
#include "core/f2/inspect.h"
#include "core/maint/maint.h"
#include "core/manifest_combiner.h"
#include "core/parbuild.h"
#include "core/progress_internal.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/steps.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#ifdef SIFT_TESTING
#include "core/test_guc.h"
#endif
#define CACHE_BLOCK_MAX (64 * 1024)
#define PROGRESS_SLOTS 256
#define SW_BATCH_PAGES 8
#ifdef BGWORKER_INTERRUPTIBLE
#define SIFT_BGW_INTERRUPTIBLE BGWORKER_INTERRUPTIBLE
#else
#define SIFT_BGW_INTERRUPTIBLE 0
#endif
typedef struct R3Hooks {
	planner_hook_type planner;
#if PG_VERSION_NUM < 190000
	get_relation_info_hook_type rel_info;
#else
	build_simple_rel_hook_type simple_rel;
#endif
	set_rel_pathlist_hook_type rel_paths;
	set_join_pathlist_hook_type join_paths;
	create_upper_paths_hook_type upper_paths;
	ExecutorStart_hook_type start;
	ExecutorRun_hook_type run;
	ExecutorFinish_hook_type finish;
} R3Hooks;
typedef struct R3ResLabels {
	const char *reduction, *role;
} R3ResLabels;
#define R3_G(d, v) extern d; d = v
#define R3_G0(d) extern d; d
int			sift_backend_cache_kb = 32 * 1024;
bool		sift_progress_notices = true;
bool		sift_new_format_journal;
SiftScanCacheStats *sift_active_cache_stats = NULL;
R3_G(bool sift_standby_conflicts, true);
int			sift_log_min_duration = 1000;
int			sift_vacuum_parallel_workers = 0;
R3_G(int sift_max_maint_workers_val, 2);
R3_G(int sift_r3_census_kb_val, -1);
R3_G(char *sift_r3_session_build_val, "");
R3_G0(R3Hooks sift_r3_before_hooks);
R3_G0(R3Hooks sift_r3_sift_hooks);
R3_G0(bool sift_r3_plan_bypass);
#if PG_VERSION_NUM >= 180000
extern int	sift_r3_explain_ext_id;
#endif
static SiftRing major_memo_ring;
static SiftCatMemo opclass_memo_ring = SIFT_CATMEMO_SYSCACHES(CLAOID, TYPEOID, CASTSOURCETARGET);
#ifdef SIFT_TESTING
bool		sift_cache_stress;
int			sift_test_progress_gate = 0;
bool		sift_test_progress_off = false;
bool		sift_test_create_format1;
bool		sift_test_ahead_cold = false;
uint64		sift_test_sr_demand = 0;
uint64		sift_test_sr_ahead = 0;
R3_G(int sift_test_disk_blocks, 0);
int			sift_test_worker_lease_ms = 0;
int			sift_test_par_workers = 0;
SiftPlanWork *sift_plan_work;
R3_G0(SiftPlanWork sift_r3_last_work);
R3_G0(ExecutorRun_hook_type sift_r3_census_prev_run);
R3_G0(ProcessUtility_hook_type sift_r3_census_prev_util);
#endif
const SiftPhase sift_phases[SIFT_PHASE_COUNT] = {
#define X(key, ...) [SIFT_PHASE_##key] = {__VA_ARGS__},
	SIFT_OPERATIONS(X)
#undef X
};
const SiftResource sift_resources[SIFT_RESOURCE_COUNT] = {
#define X(key, phase, unit, kind, reduction, role, ...) [SIFT_RESOURCE_##key] = {SIFT_PHASE_##phase, SIFT_UNIT_##unit, SIFT_BOUND_##kind, #unit, #kind, SIFT_REDUCE_##reduction, SIFT_ROLE_##role, __VA_ARGS__},
	SIFT_RESOURCES(X)
#undef X
};
static const R3ResLabels crt_res_labels[SIFT_RESOURCE_COUNT] = {
#define X(key, phase, unit, kind, reduction, role, ...) [SIFT_RESOURCE_##key] = {#reduction, #role},
	SIFT_RESOURCES(X)
#undef X
};
extern bool sift_crt_dispatch_rel_is_plain(Oid);
extern SiftWorkerMain sift_crt_start_worker(const void *);
extern void sift_crt_worker_connected(const char *, const char *);
extern void sift_crt_census_stmt_begin(void);
extern void sift_crt_census_stmt_abort(void);
extern void sift_crt_census_stmt_end(const char *);
extern SiftStatus sift_crt_rescan_relation(Oid, SiftErrBuf *);
extern SiftStatus sift_crt_status_candidate(void *, void *, bool *, SiftErrBuf *);
extern bool sift_crt_reads_apply_meta(SiftMetaReads *, const void *, int, SiftMetaReads *);
#define CRT_TRY SiftStatus status; SIFT_HOST_TRY(err, status) {
#define CRT_BEGIN(proto) extern proto; proto { CRT_TRY
#define CRT_FINISH } SIFT_HOST_CATCH(); return status;
#define CRT_END CRT_FINISH }
#define CRT_READ(proto) extern proto; proto {
#define CRT_QUERY(proto, ...) extern proto; proto { __VA_ARGS__ }
#define CRT_ACTION(proto, ...) CRT_BEGIN(proto) __VA_ARGS__ CRT_END
CRT_QUERY(const char *sift_r3_host_rel_name(Relation r), return RelationGetRelationName(r);)
CRT_QUERY(Oid sift_r3_host_rel_oid(Relation r), return RelationGetRelid(r);)
CRT_QUERY(int64 sift_r3_host_now_us(void), return GetCurrentTimestamp();)
CRT_ACTION(SiftStatus sift_r3_host_check_interrupts(SiftErrBuf *err), CHECK_FOR_INTERRUPTS();)
CRT_ACTION(SiftStatus sift_r3_host_alloc_exact_cx(MemoryContext p, const char *n, MemoryContext *o, SiftErrBuf *err), *o = AllocSetContextCreateInternal(p, n, 0, SIFT_MEM_EXACT_BLOCK, SIFT_MEM_EXACT_BLOCK);)
CRT_ACTION(SiftStatus sift_r3_host_cache_create_child(MemoryContext p, const char *n, MemoryContext *o, SiftErrBuf *err), *o = AllocSetContextCreateInternal(p, n, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX);)
CRT_QUERY(Size sift_r3_host_mcxt_allocated(MemoryContext cx, bool rec), return MemoryContextMemAllocated(cx, rec);)
CRT_QUERY(MemoryContext sift_r3_host_mcxt_chunk_ctx(void *ptr), return GetMemoryChunkContext(ptr);)
CRT_QUERY(uint64 sift_r3_host_read_next_fxid(void), return U64FromFullTransactionId(ReadNextFullTransactionId());)
CRT_QUERY(bool sift_r3_host_recovery_in_progress(void), return RecoveryInProgress();)
CRT_QUERY(void sift_par_host_pfree(void *p), if (p) pfree(p);)
#ifndef SIFT_TEST_CHECK_H
CRT_QUERY(MemoryContext sift_shm_create_context(const char *name), return AllocSetContextCreateInternal(TopMemoryContext, name, ALLOCSET_SMALL_SIZES);)
#endif
ErrorData *
sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags) {
	const MemoryContext old_cx = CurrentMemoryContext, target = err_cx ? err_cx : old_cx;
	const ResourceOwner old_owner = CurrentResourceOwner;
	SiftFfiFrame *const saved_ffi_top = sift_ffi_top;
	ErrorData *volatile e = NULL;
	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(run_cx ? run_cx : old_cx);
	SIFT_PG_TRY_QUIET(); {
		fn(arg);
		if (flags & SIFT_SUBXACT_ROLLBACK)
			RollbackAndReleaseCurrentSubTransaction();
		else
			ReleaseCurrentSubTransaction();
	}
	SIFT_PG_CATCH_QUIET(); {
		sift_ffi_top = saved_ffi_top;
		MemoryContextSwitchTo(target);
		e = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old_cx);
	CurrentResourceOwner = old_owner;
	if (e != NULL && !(flags & SIFT_SUBXACT_CATCH_CANCEL) && sift_subxact_must_rethrow(e))
		sift_subxact_rethrow(e);
	return e;
}
void
sift_subxact_warn_free(ErrorData *e, const char *fmt, ...) {
	va_list		args;
	char		msg[256];
	(void) sift_damage_caught(e);
	va_start(args, fmt);
	vsnprintf(msg, sizeof(msg), fmt, args);
	va_end(args);
	ereport(WARNING, (errmsg("%s", msg), errdetail("%s: %s%s%s", unpack_sql_state(e->sqlerrcode), e->message, e->detail != NULL ? ": " : "", e->detail != NULL ? e->detail : "")));
	FreeErrorData(e);
}
static bool
crt_cache_check(int *nv pg_attribute_unused(), void **ex, GucSource src) {
	bool *p = guc_malloc(LOG, sizeof(bool));
	if (p == NULL) return false;
	*p = (src != PGC_S_DEFAULT);
	*ex = p;
	return true;
}
static bool
crt_session_build_check(char **nv pg_attribute_unused(), void **ex pg_attribute_unused(), GucSource src) {
	return (src == PGC_S_DEFAULT || src == PGC_S_OVERRIDE) ? true : (GUC_check_errdetail("pg_sift sets it to the build the session loaded."), false);
}
#ifdef SIFT_TESTING
#define R3_CENSUS_WRAP(fn, sig, prev, std, ca, qexpr) static void fn sig { PG_TRY(); { sift_crt_census_stmt_begin(); if (prev) prev ca; else std ca; } PG_CATCH(); { sift_crt_census_stmt_abort(); PG_RE_THROW(); } PG_END_TRY(); sift_crt_census_stmt_end(qexpr); }
R3_CENSUS_WRAP(crt_census_run, (SIFT_RUN_PARAMS), sift_r3_census_prev_run, standard_ExecutorRun, (SIFT_RUN_ARGS), qd->sourceText)
R3_CENSUS_WRAP(crt_census_util, (PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext ctx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc), sift_r3_census_prev_util, standard_ProcessUtility, (ps, q, ro, ctx, p, e, d, qc), q)
#endif
static bool
crt_plain_walker(Node *n, void *ctx) {
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Const) || IsA(n, Param)) return false;
	if ((IsA(n, FuncExpr) && ((const FuncExpr *) n)->funcid >= FirstNormalObjectId) ||
		((IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) && ((const OpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, Aggref) && ((const Aggref *) n)->aggfnoid >= FirstNormalObjectId) ||
		(IsA(n, WindowFunc) && ((const WindowFunc *) n)->winfnoid >= FirstNormalObjectId))
		return true;
	if (IsA(n, RowCompareExpr)) {
		foreach_oid(opno, ((const RowCompareExpr *) n)->opnos)
	if (opno >= FirstNormalObjectId) return true;
	}
	if (IsA(n, RangeTblEntry))
		return ((const RangeTblEntry *) n)->rtekind == RTE_RELATION && (!sift_crt_dispatch_rel_is_plain(((const RangeTblEntry *) n)->relid) || ((const RangeTblEntry *) n)->tablesample != NULL || ((const RangeTblEntry *) n)->securityQuals != NIL);
	return IsA(n, Query) ? query_tree_walker((Query *) n, crt_plain_walker, ctx, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES) : expression_tree_walker(n, crt_plain_walker, ctx);
}
static PlannedStmt *
crt_entry_planner(SIFT_PLANNER_PARAMS) {
	bool		prev = sift_r3_plan_bypass, bypass;
	PlannedStmt *stmt;
	if (!sift_db_has_extension())
		return sift_r3_before_hooks.planner ? sift_r3_before_hooks.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
	bypass = !(sift_explain_refusals || sift_store_ops_any_am() || parse->utilityStmt != NULL) && !query_tree_walker(parse, crt_plain_walker, NULL, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
	sift_r3_plan_bypass = bypass;
	if (!bypass)
		sift_meta_plan_cache_begin();
	PG_TRY(); {
		stmt = bypass ? (sift_r3_before_hooks.planner ? sift_r3_before_hooks.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse))) : sift_r3_sift_hooks.planner(SIFT_PLANNER_ARGS(parse));
	} PG_FINALLY(); {
		if (!bypass)
			sift_meta_plan_cache_end();
		sift_r3_plan_bypass = prev;
	} PG_END_TRY();
	return stmt;
}
#ifdef SIFT_TESTING
static PlannedStmt *
crt_test_planner(SIFT_PLANNER_PARAMS) {
	SiftPlanWork w = {0}, *parent = sift_plan_work;
	PlannedStmt *stmt;
	sift_plan_work = &w;
	PG_TRY(); {
		stmt = crt_entry_planner(SIFT_PLANNER_ARGS(parse));
		sift_r3_last_work = w;
	} PG_FINALLY(); {
		sift_plan_work = parent;
	} PG_END_TRY();
	return stmt;
}
#endif
#define R3_GLOB_HOOK(fn, fld, prm, ca) static void fn prm { if (!sift_r3_plan_bypass && sift_db_has_extension()) { sift_meta_plan_cache_begin_glob(r->glob); PG_TRY(); { sift_r3_sift_hooks.fld ca; } PG_FINALLY(); { sift_meta_plan_cache_end_glob(true); } PG_END_TRY(); } else if (sift_r3_before_hooks.fld) sift_r3_before_hooks.fld ca; }
R3_GLOB_HOOK(crt_entry_rel_paths, rel_paths, (PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte), (r, rel, rti, rte))
R3_GLOB_HOOK(crt_entry_join_paths, join_paths, (PlannerInfo *r, RelOptInfo *j, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *e), (r, j, o, i, jt, e))
R3_GLOB_HOOK(crt_entry_upper_paths, upper_paths, (PlannerInfo *r, UpperRelationKind s, RelOptInfo *i, RelOptInfo *o, void *e), (r, s, i, o, e))
#if PG_VERSION_NUM < 190000
static void crt_entry_rel_info(PlannerInfo *root, Oid relid, bool inh, RelOptInfo *rel)
{
	get_relation_info_hook_type fp = (!sift_r3_plan_bypass && sift_db_has_extension()) ? sift_r3_sift_hooks.rel_info : sift_r3_before_hooks.rel_info;
	if (fp)
		fp(root, relid, inh, rel);
}
#else
static void crt_entry_simple_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte)
{
	build_simple_rel_hook_type fp = (!sift_r3_plan_bypass && sift_db_has_extension()) ? sift_r3_sift_hooks.simple_rel : sift_r3_before_hooks.simple_rel;
	if (fp)
		fp(root, rel, rte);
}
#endif
void sift_r3_pg_rel_info_hook_sync(bool end) {
#if PG_VERSION_NUM < 190000
	if (!end)
		sift_r3_before_hooks.rel_info = get_relation_info_hook;
	else if ((sift_r3_sift_hooks.rel_info = get_relation_info_hook) != sift_r3_before_hooks.rel_info)
		get_relation_info_hook = crt_entry_rel_info;
#else
	if (!end)
		sift_r3_before_hooks.simple_rel = build_simple_rel_hook;
	else if ((sift_r3_sift_hooks.simple_rel = build_simple_rel_hook) != sift_r3_before_hooks.simple_rel)
		build_simple_rel_hook = crt_entry_simple_rel;
#endif
}
static void
crt_entry_run(SIFT_RUN_PARAMS) {
	if (!sift_db_has_extension()) {
		if (sift_r3_before_hooks.run)
			sift_r3_before_hooks.run(SIFT_RUN_ARGS);
		else
			standard_ExecutorRun(SIFT_RUN_ARGS);
	} else if (count == 0 && !sift_agg_fuse_run_active())
		sift_r3_sift_hooks.run(SIFT_RUN_ARGS);
	else {
		SiftAggFuseRunScope sc;
		sift_agg_fuse_run_enter(&sc, qd ? qd->estate : NULL, count != 0);
		PG_TRY(); {
			sift_r3_sift_hooks.run(SIFT_RUN_ARGS);
	} PG_FINALLY(); {
			sift_agg_fuse_run_leave(&sc);
	} PG_END_TRY();
	}
}
PGDLLEXPORT void
sift_worker_main(Datum main_arg) {
	SiftWorkerMain fn = sift_crt_start_worker(MyBgworkerEntry->bgw_extra);
	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	BackgroundWorkerInitializeConnectionByOid(*(const Oid *) MyBgworkerEntry->bgw_extra, InvalidOid, 0);
	sift_crt_worker_connected(MyBgworkerEntry->bgw_type, MyBgworkerEntry->bgw_name);
	SIFT_INVARIANT(fn != NULL, "sift: no main for worker");
	fn(main_arg);
}
#define CRT_SQL(fn) PG_FUNCTION_INFO_V1(fn); extern SiftStatus fn##_entry(FunctionCallInfo, Datum *, bool *, SiftErrBuf *); extern PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS); PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { Datum d = 0; bool n = false; SIFT_RS_CALL(NULL, fn##_entry(fcinfo, &d, &n, &_sift_eb)); if (n) PG_RETURN_NULL(); return d; }
CRT_SQL(sift_resource_usage)
CRT_SQL(sift_resource_bounds)
CRT_SQL(sift_progress_rows)
CRT_SQL(sift_scope_refresh_as_owner)
CRT_SQL(sift_in_follow_refresh)
CRT_SQL(sift_check_raise)
CRT_SQL(sift_check_one)
#ifdef SIFT_TESTING
CRT_SQL(sift_test_progress_frames)
CRT_SQL(sift_test_limits)
CRT_SQL(sift_test_xact_dispatches)
CRT_SQL(sift_test_plan_work)
#endif
static bool
crt_fl_visit(BlockNumber blk, const SiftFreeListData *fl, void *arg) {
	return ((bool (*)(BlockNumber, const SiftFreeExtent *, uint32, void *)) ((void **) arg)[0])(blk, fl->ext, fl->n, ((void **) arg)[1]);
}
typedef struct { void *target, *arg; bool result; } CrtSubtransaction;
static void rescan_relation(void *arg) {
    SiftErrBuf err = {0};
    SiftStatus status = sift_crt_rescan_relation(*(Oid *) arg, &err);
    if (status != SIFT_STATUS_OK)
        sift_pg_raise_status(NULL, status, &err);
}
static void check_restart(void *arg) {
    CrtSubtransaction *s = arg;
    s->result = sift_derived_wants_restart(s->target);
}
static void status_candidate(void *arg) {
    CrtSubtransaction *s = arg;
    SiftErrBuf err = {0};
    SiftStatus status = sift_crt_status_candidate(s->target, s->arg, &s->result, &err);
    if (status != SIFT_STATUS_OK)
        sift_pg_raise_status(NULL, status, &err);
}
typedef struct { const void *items; int count; SiftMetaReads *scans; } CrtReads;
static bool apply_reads(SiftMetaPageData *m, void *arg) {
    CrtReads *s = arg;
    return sift_crt_reads_apply_meta(m->reads, s->items, s->count, s->scans);
}
extern SiftStatus sift_crt_pg_alloc(MemoryContext p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_alloc(MemoryContext p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) (MemoryContextAlloc(p0 ? p0 : CurrentMemoryContext, u0)); CRT_FINISH
}
extern SiftStatus sift_crt_pg_alloc_zero(MemoryContext p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_alloc_zero(MemoryContext p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) (MemoryContextAllocZero(p0 ? p0 : CurrentMemoryContext, u0)); CRT_FINISH
}
extern SiftStatus sift_crt_pg_resize_huge(MemoryContext p0, void *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_resize_huge(MemoryContext p0, void *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) ((p1 ? repalloc_huge(p1, u0) : MemoryContextAllocHuge(p0, u0))); CRT_FINISH
}
extern SiftStatus sift_crt_pg_alloc_aligned(MemoryContext p0, uint64 u0, uint64 u1, uint64 u2, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_alloc_aligned(MemoryContext p0, uint64 u0, uint64 u1, uint64 u2, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) (MemoryContextAllocAligned(p0 ? p0 : CurrentMemoryContext, u0, u1, (int) u2)); CRT_FINISH
}
extern SiftStatus sift_crt_pg_resize(void *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_resize(void *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) (repalloc(p0, u0)); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_strdup(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) ((void *) pstrdup(p0));)
extern SiftStatus sift_crt_pg_alloc_owner(void *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_alloc_owner(void *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) (MemoryContextAlloc(GetMemoryChunkContext(p0), u0)); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_create_allocset(MemoryContext p0, const char *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (AllocSetContextCreateInternal(p0 ? p0 : CurrentMemoryContext, p1, SIFT_MEM_INIT_BLOCK, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK));)
CRT_ACTION(SiftStatus sift_crt_pg_create_generation(MemoryContext p0, const char *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (GenerationContextCreate(p0, p1, SIFT_MEM_INIT_BLOCK, SIFT_MEM_GEN_BLOCK, SIFT_MEM_MAX_BLOCK));)
CRT_ACTION(SiftStatus sift_crt_pg_create_cache_root(uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (AllocSetContextCreate(TopMemoryContext, "SiftBackendCacheContext", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX));)
CRT_ACTION(SiftStatus sift_crt_pg_create_cache_child(MemoryContext p0, const char *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (AllocSetContextCreateInternal(p0, p1, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX));)
CRT_BEGIN(SiftStatus sift_crt_pg_create_slab(uint64 u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	MemoryContextCounters st = {0};
	MemoryContext cx = SlabContextCreate(TopMemoryContext, "SiftCacheBudgetTrack", 2048, u0);
	MemoryContextMemConsumed(cx, &st);
	*out_u1 = st.totalspace - MemoryContextMemAllocated(cx, false);
	*out_ret = (uint64) (uintptr_t) cx;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_bms_add(Bitmapset *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) bms_add_member(p0, (int) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_cache_oldest(const SiftCacheKind *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = p0->oldest(p0->ctx);)
CRT_ACTION(SiftStatus sift_crt_pg_evict_one(const SiftCacheKind *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = p0->evict_one(p0->ctx);)
CRT_ACTION(SiftStatus sift_crt_pg_evict_all(const SiftCacheKind *p0, SiftErrBuf *err), sift_cache_kind_evict_all(p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_enter_owner(void *p0, uint64 *out_ret, SiftErrBuf *err))
	ResourceOwner *slot = p0, old = CurrentResourceOwner;
	if (*slot == NULL)
		*slot = ResourceOwnerCreate(NULL, "sift_sortruns");
	CurrentResourceOwner = *slot;
	*out_ret = (uint64) (uintptr_t) old;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_create_buffile(MemoryContext p0, uint64 *out_ret, SiftErrBuf *err))
	MemoryContext old = MemoryContextSwitchTo(p0);
	BufFile *bf = BufFileCreateTemp(false);
	MemoryContextSwitchTo(old);
	*out_ret = (uint64) (uintptr_t) bf;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_seek_block(BufFile *p0, int64 i1, SiftErrBuf *err), BufFileSeekBlock(p0, i1);)
CRT_ACTION(SiftStatus sift_crt_pg_quote_ident(Relation p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) quote_qualified_identifier(sift_extension_any_held() ? NULL : get_namespace_name(RelationGetNamespace(p0)), RelationGetRelationName(p0));)
CRT_ACTION(SiftStatus sift_crt_pg_init_srf(FunctionCallInfo p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (InitMaterializedSRF(p0, 0), (uint64) (uintptr_t) p0->resultinfo);)
CRT_ACTION(SiftStatus sift_crt_pg_put_values(ReturnSetInfo *p0, Datum *p1, bool *p2, SiftErrBuf *err), tuplestore_putvalues(p0->setResult, p0->setDesc, p1, p2);)
CRT_ACTION(SiftStatus sift_crt_pg_progress_open(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) relation_open(sift_rel_must_exist((Oid) u0), AccessShareLock);)
CRT_ACTION(SiftStatus sift_crt_pg_end_scan_tx(SiftErrBuf *err), PopActiveSnapshot(), CommitTransactionCommand();)
extern SiftStatus sift_crt_pg_alloc_local(uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_alloc_local(uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY *out_ret = (uint64) (uintptr_t) palloc_aligned(SW_BATCH_PAGES * sizeof(PGIOAlignedBlock), PG_IO_ALIGN_SIZE, 0); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_begin_stream(Relation p0, BufferAccessStrategy p1, ReadStreamBlockNumberCB p2, void *p3, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) read_stream_begin_relation((int) u0, p1, p0, MAIN_FORKNUM, p2, p3, (size_t) u1);)
CRT_ACTION(SiftStatus sift_crt_pg_default_class(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = GetDefaultOpClass((Oid) u0, BTREE_AM_OID);)
CRT_ACTION(SiftStatus sift_crt_pg_extend_zeroed(Relation p0, BufferAccessStrategy p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) ExtendBufferedRelTo(BMR_REL(p0), MAIN_FORKNUM, p1, 0, (BlockNumber) u0, RBM_ZERO_AND_LOCK);)
CRT_ACTION(SiftStatus sift_crt_pg_check_direct(SiftCheckStep p0, void *p1, SiftErrBuf *err), (p0)(p1);)
CRT_ACTION(SiftStatus sift_crt_pg_cstring_text(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (CStringGetTextDatum(p0));)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_uint(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) ((u0 <= PG_INT64_MAX ? NumericGetDatum(int64_to_numeric(u0)) : DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, u0)), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))));)
CRT_ACTION(SiftStatus sift_crt_pg_text_csv(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall2Coll(text_to_array, C_COLLATION_OID, CStringGetTextDatum(p0), CStringGetTextDatum(",")));)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_sub(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall2(numeric_sub, (Datum) u0, (Datum) u1));)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_in(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall3(numeric_in, CStringGetDatum(p0), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)));)
CRT_ACTION(SiftStatus sift_crt_pg_result_row(FunctionCallInfo p0, Datum *p1, bool *p2, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (sift_result_row(p0, p1, p2));)
CRT_ACTION(SiftStatus sift_crt_pg_open_group(ExplainState *p0, const char *p1, const char *p2, uint64 u0, SiftErrBuf *err), ExplainOpenGroup(p1, p2, u0 != 0, p0);)
CRT_ACTION(SiftStatus sift_crt_pg_close_group(ExplainState *p0, const char *p1, const char *p2, uint64 u0, SiftErrBuf *err), ExplainCloseGroup(p1, p2, u0 != 0, p0);)
CRT_ACTION(SiftStatus sift_crt_pg_explain_text(ExplainState *p0, const char *p1, const char *p2, SiftErrBuf *err), ExplainPropertyText(p1, p2, p0);)
CRT_ACTION(SiftStatus sift_crt_pg_explain_int(ExplainState *p0, const char *p1, const char *p2, int64 i1, SiftErrBuf *err), ExplainPropertyInteger(p1, p2, i1, p0);)
CRT_ACTION(SiftStatus sift_crt_pg_explain_uint(ExplainState *p0, const char *p1, const char *p2, uint64 u0, SiftErrBuf *err), ExplainPropertyUInteger(p1, p2, u0, p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_explain_float(ExplainState *p0, const char *p1, const char *p2, uint64 u0, int64 i1, SiftErrBuf *err))
	double fv;
	memcpy(&fv, &u0, sizeof(fv));
	ExplainPropertyFloat(p1, p2, fv, (int) i1, p0);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_bm25_stats(Relation p0, SiftIndexStats *p1, SiftErrBuf *err), sift_bm25_stats(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_f2_stats(Relation p0, SiftIndexStats *p1, SiftErrBuf *err), sift_f2_index_stats(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_col_stats(Relation p0, SiftIndexStats *p1, SiftErrBuf *err), sift_col_stats(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_open_index(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) index_open((Oid) u0, (LOCKMODE) i1);)
CRT_BEGIN(SiftStatus sift_crt_pg_phase_total(Relation p0, const char *p1, SiftBoundValue *p2, SiftErrBuf *err))
	const SiftInspectOps *ops = sift_meta_inspect_ops(sift_meta_peek_format(p0), false);
	*p2 = ops ? sift_bound_value(ops->progress_total(p0, strcmp(p1, "promote") == 0)) : sift_bound_unknown();
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_test_wait(int64 i1, SiftErrBuf *err))
#ifdef SIFT_TESTING
	sift_test_wait((int) i1);
#endif
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_gate_verify(SiftErrBuf *err))
#ifdef SIFT_TESTING
	SIFT_TEST_GATE(sift_test_check_gate, 19);
#endif
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_run_phase(int64 i1, SiftErrBuf *err))
#ifdef SIFT_TESTING
	sift_test_phase_wait(i1 ? SIFT_TEST_PHASE_SRUN_MERGE : SIFT_TEST_PHASE_SRUN_WRITE);
#endif
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_disk_limit(uint64 u0, SiftErrBuf *err))
#ifdef SIFT_TESTING
	if (sift_test_disk_blocks > 0 && (BlockNumber) u0 > (BlockNumber) sift_test_disk_blocks)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: no space left on device"))); /* check-errors: allow */
#endif
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_notice(const char *p0, SiftErrBuf *err), ereport(NOTICE, (errmsg("%s", p0)));)
CRT_BEGIN(SiftStatus sift_crt_pg_row_visible(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
	HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) u0));
	bool ok = HeapTupleIsValid(tup) && ((Form_pg_class) GETSTRUCT(tup))->relfilenode == (RelFileNumber) u1;
	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	*out_ret = ok;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_walk_freelist(Relation p0, void *p1, void *p2, uint64 *out_ret, SiftErrBuf *err))
	Buffer mb = lock_meta(p0, SIFT_BUF_LOCK_SHARE);
	BlockNumber hwm = META(BufferGetPage(mb))->high_water;
	if (p1 != NULL) {
		void *w[2] = {p1, p2};
		sift_freelist_walk(p0, mb, crt_fl_visit, w);
	}
	UnlockReleaseBuffer(mb);
	*out_ret = hwm;
CRT_END
extern SiftStatus sift_crt_pg_read_page(Relation, void *, BlockNumber, uint64, int, uint32 *, SiftErrBuf *);
SiftStatus sift_crt_pg_read_page(Relation index, void *dst, BlockNumber block, uint64 gen, int type, uint32 *used, SiftErrBuf *err)
{
	CRT_TRY
		Buffer buf = read_share_locked(index, block);
		Page page = BufferGetPage(buf);
		sift_store_check_page(index, buf, (SiftPageType) type, gen);
		*used = SiftPageGetUsed(page);
		memcpy(dst, SiftPageGetData(page), Min(*used, SIFT_PAGE_PAYLOAD));
		UnlockReleaseBuffer(buf);
	CRT_FINISH
}
extern SiftStatus sift_crt_pg_peek_meta(Relation, Buffer, void *, bool *, bool *, uint16 *, uint32 *, SiftErrBuf *);
SiftStatus sift_crt_pg_peek_meta(Relation index, Buffer held, void *dst, bool *is_new, bool *valid, uint16 *type, uint32 *used, SiftErrBuf *err)
{
	CRT_TRY
		Buffer buf = held ? held : ReadBufferExtended(index, MAIN_FORKNUM, 0, RBM_NORMAL, NULL);
		Page page;
		if (!held)
			LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		*is_new = PageIsNew(page);
		*valid = !*is_new && sift_page_layout_ok(page);
		*type = *valid ? SiftPageGetOpaque(page)->type : 0;
		*used = *valid ? SiftPageGetUsed(page) : 0;
		if (*used)
			memcpy(dst, SiftPageGetData(page), Min(*used, SIFT_PAGE_PAYLOAD));
		if (!held)
			UnlockReleaseBuffer(buf);
	CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_removable(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_store_removable(p0, FullTransactionIdFromU64(u0));)
CRT_ACTION(SiftStatus sift_crt_pg_nblocks(Relation p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = RelationGetNumberOfBlocks(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_visit_extent(SiftExtentVisit p0, void *p1, const char *p2, uint64 u0, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *err), (p0)(p1, p2, u0, (BlockNumber) u1, u2, u3 != 0);)
CRT_ACTION(SiftStatus sift_crt_pg_read_dir(Relation p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) sift_dir_read(p0);)
extern SiftStatus sift_crt_pg_read_view(Relation p0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_read_view(Relation p0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY bool lk = true;
		SIFT_TEST_MUTANT(4, lk = false);
		if (lk)
			LockPage(p0, SIFT_MAINT_LOCK_BLKNO, ShareLock);
*out_ret = (uint64) (uintptr_t) sift_dir_read(p0); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_col_failure(Relation p0, const ErrorData *p1, SiftErrBuf *err), sift_col_meta_note_failure(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_track_step(Relation p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) sift_col_f1_track_step(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_maint_step(Relation p0, const SiftMaintClaim *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) sift_f2_maint_step(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_quarantine_info(Relation p0, int *p1, void *p2, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_f2_quarantine_info(p0, p1, (char *) p2, u0);)
CRT_ACTION(SiftStatus sift_crt_pg_rescan(Relation p0, SiftErrBuf *err), sift_f2_rescan_rel(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_request(Relation p0, SiftErrBuf *err), sift_derived_request(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_request_worker(Relation p0, uint64 u0, SiftErrBuf *err), sift_maint_request_worker(p0, u0 ? SIFT_WK_COL_MAINT : SIFT_WK_BM25_MAINT);)
CRT_BEGIN(SiftStatus sift_crt_pg_rescan_one(Oid oid, SiftErrBuf *err))
	ErrorData *e = sift_run_in_subxact(rescan_relation, &oid, NULL, NULL, 0);
	if (e)
		FreeErrorData(e);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_restart_derived(Relation index, bool *restart, SiftErrBuf *err))
	CrtSubtransaction st = {index, NULL, false};
	ErrorData *e = sift_run_in_subxact(check_restart, &st, NULL, NULL, 0);
	*restart = !e && st.result;
	if (e)
		FreeErrorData(e);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_run_step(SiftCheckStep step, void *arg, MemoryContext cx, ErrorData **error, int *code, SiftErrBuf *err))
	*error = sift_run_in_subxact(step, arg, NULL, cx, 0);
	*code = *error ? (*error)->sqlerrcode : 0;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_status_row(void *candidate, void *row, MemoryContext cx, ErrorData **error, uint64 *result, SiftErrBuf *err))
	CrtSubtransaction st = {candidate, row, false};
	*error = sift_run_in_subxact(status_candidate, &st, NULL, cx, 0);
	*result = st.result;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_extent_add(SiftExtentList *p0, uint64 u0, SiftErrBuf *err), sift_extlist_add(p0, (BlockNumber) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_write_bytes(SiftWriteBytes p0, void *p1, void *p2, uint64 u0, SiftErrBuf *err), (p0)(p1, p2, u0);)
CRT_ACTION(SiftStatus sift_crt_pg_spool_write(SiftSpool *p0, void *p1, uint64 u0, SiftErrBuf *err), sift_spool_write(p0, p1, u0);)
extern SiftStatus sift_crt_pg_next_buffer(ReadStream *p0, uint64 u0, uint64 *out_u1, int64 *out_i0, SiftErrBuf *err);
SiftStatus sift_crt_pg_next_buffer(ReadStream *p0, uint64 u0, uint64 *out_u1, int64 *out_i0, SiftErrBuf *err)
{
	CRT_TRY void *per = NULL;
		Buffer b = read_stream_next_buffer(p0, u0 ? &per : NULL);
		*out_i0 = b;
		if (u0 && BufferIsValid(b))
			*out_u1 = *(uint32 *) per; CRT_FINISH
}
extern SiftStatus sift_crt_pg_read_buffer(Relation index, BlockNumber block, bool timed, uint64 *elapsed, Buffer *buffer, SiftErrBuf *err);
SiftStatus sift_crt_pg_read_buffer(Relation index, BlockNumber block, bool timed, uint64 *elapsed, Buffer *buffer, SiftErrBuf *err)
{
	CRT_TRY
		instr_time start, end;
		if (timed)
			INSTR_TIME_SET_CURRENT(start);
		*buffer = ReadBufferExtended(index, MAIN_FORKNUM, block, RBM_NORMAL, sift_maint_ring);
		*elapsed = 0;
		if (timed) {
			INSTR_TIME_SET_CURRENT(end);
			INSTR_TIME_SUBTRACT(end, start);
			*elapsed = INSTR_TIME_GET_MICROSEC(end);
		}
	CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_page_data(Relation index, uint64 gen, bool lock, Buffer buf, uint32 *used, const void **data, SiftErrBuf *err))
	if (lock)
		LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(index, buf, SIFT_PT_DATA, gen);
	*used = SiftPageGetUsed(BufferGetPage(buf));
	*data = SiftPageGetData(BufferGetPage(buf));
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_wait_latch(uint64 u0, int64 i0, SiftErrBuf *err))
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (long) i0, (uint32) u0);
	ResetLatch(MyLatch);
	CHECK_FOR_INTERRUPTS();
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_lower_ascii(uint64 u0, uint64 *out_ret, SiftErrBuf *err))
	char *low = str_tolower("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 26, (Oid) u0);
	bool ok = strcmp(low, "abcdefghijklmnopqrstuvwxyz") == 0;
	pfree(low);
	*out_ret = ok;
CRT_END
extern SiftStatus sift_crt_pg_log_reuse(void *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_log_reuse(void *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY Relation idx = p0;
		FullTransactionId h = FullTransactionIdFromU64(u1);
		xl_btree_reuse_page r = {.locator = idx->rd_locator, .block = (BlockNumber) u0, .snapshotConflictHorizon = h};
		if (!sift_standby_conflicts || !FullTransactionIdIsValid(h) || !XLogStandbyInfoActive() || !RelationNeedsWAL(idx))
		{ *out_ret = 0; goto done; }
		XLogBeginInsert();
		XLogRegisterData((char *) &r, SizeOfBtreeReusePage);
		XLogInsert(RM_BTREE_ID, XLOG_BTREE_REUSE_PAGE);
		*out_ret = 1;
done: ;  CRT_FINISH
}
extern SiftStatus sift_crt_pg_log_pages(void *p0, void *p1, void *p2, int64 i0, SiftErrBuf *err);
SiftStatus sift_crt_pg_log_pages(void *p0, void *p1, void *p2, int64 i0, SiftErrBuf *err)
{
	CRT_TRY Relation idx = p0;
		Buffer *b = p1;
		Page *s = p2;
		int n = (int) i0;
		bool wal = RelationNeedsWAL(idx);
		for (int i = 0; i < n; i++)
			SIFT_INVARIANT(sift_page_layout_ok(s[i]), "sift: block %u is logged as a page that is not laid out as one of the index", BufferGetBlockNumber(b[i]));
		if (wal) {
			XLogEnsureRecordSpace(n - 1, 0);
			XLogBeginInsert();
		}
		START_CRIT_SECTION();
		for (int i = 0; i < n; i++) {
			memcpy(BufferGetPage(b[i]), s[i], BLCKSZ);
			MarkBufferDirty(b[i]);
			if (wal)
				XLogRegisterBuffer(i, b[i], REGBUF_FORCE_IMAGE | REGBUF_STANDARD);
		}
		if (wal) {
			XLogRecPtr lsn = XLogInsert(RM_XLOG_ID, XLOG_FPI);
			for (int i = 0; i < n; i++)
				PageSetLSN(BufferGetPage(b[i]), lsn);
		}
		END_CRIT_SECTION();
		sift_progress_build_pages(n); CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_depend_begin(void *p0, uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *err))
	SiftDependScan *s = p0;
	ScanKeyData k[2];
	bool d = u2 != 0;
	s->dependents = d; s->catalog = table_open(DependRelationId, AccessShareLock);
	ScanKeyInit(&k[0], d ? Anum_pg_depend_refclassid : Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) u0));
	ScanKeyInit(&k[1], d ? Anum_pg_depend_refobjid : Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) u1));
	s->scan = systable_beginscan(s->catalog, d ? DependReferenceIndexId : DependDependerIndexId, true, NULL, 2, k);
CRT_END
extern SiftStatus sift_crt_pg_depend_next(void *p0, SiftDependEdge *p1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_depend_next(void *p0, SiftDependEdge *p1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY SiftDependScan *s = p0;
for (HeapTuple t; HeapTupleIsValid(t = systable_getnext(s->scan));) {
				Form_pg_depend d = (Form_pg_depend) GETSTRUCT(t);
				if ((s->dependents ? d->classid : d->refclassid) == RelationRelationId) {
					*p1 = s->dependents ? (SiftDependEdge) {d->objid, d->objsubid, d->refobjsubid, d->deptype} : (SiftDependEdge) {d->refobjid, d->refobjsubid, d->objsubid, d->deptype};
		{ *out_ret = 1; goto done; }
				}
			}
		*out_ret = 0;
done: ;  CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_depend_end(void *p0, SiftErrBuf *err))
	SiftDependScan *s = p0;
	systable_endscan(s->scan);
	table_close(s->catalog, AccessShareLock);
CRT_END
extern SiftStatus sift_crt_pg_lwlock_acquire(LWLock *p0, int64 i1, SiftErrBuf *err);
SiftStatus sift_crt_pg_lwlock_acquire(LWLock *p0, int64 i1, SiftErrBuf *err)
{
	CRT_TRY LWLockAcquire(p0, (LWLockMode) i1); CRT_FINISH
}
extern SiftStatus sift_crt_pg_lock_vacuum(Relation p0, SiftErrBuf *err);
SiftStatus sift_crt_pg_lock_vacuum(Relation p0, SiftErrBuf *err)
{
	CRT_TRY LockPage(p0, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock); CRT_FINISH
}
extern SiftStatus sift_crt_pg_lock_extension(Relation p0, SiftErrBuf *err);
SiftStatus sift_crt_pg_lock_extension(Relation p0, SiftErrBuf *err)
{
	CRT_TRY LockRelationForExtension(p0, ExclusiveLock); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_init_catalog(SiftErrBuf *err), (void) sift_catalog();)
CRT_ACTION(SiftStatus sift_crt_pg_arrive_wait(SiftParBarrier *p0, uint64 u0, SiftErrBuf *err), (void) BarrierArriveAndWait(&p0->barrier, (uint32) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_sleep_joined(SiftParBarrier *p0, uint64 u0, SiftErrBuf *err), ConditionVariableSleep(&p0->joined_cv, (uint32) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_wait_workers(ParallelContext *p0, SiftErrBuf *err), WaitForParallelWorkersToFinish(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_rethrow(ErrorData *p0, SiftErrBuf *err), sift_error_rethrow(p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_lock_partition(Relation p0, uint64 u0, uint64 u1, int64 i1, int64 i2, uint64 *out_ret, SiftErrBuf *err))
	LOCKTAG tag = sift_part_lock_tag(p0->rd_lockInfo.lockRelId, (uint32) u0, (SiftPartLockKind) i1);
	*out_ret = LockAcquire(&tag, (LOCKMODE) i2, false, u1 != 0) != LOCKACQUIRE_NOT_AVAIL;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_reads_met(void *p0, Relation p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((bool (*)(Relation)) p0)(p1);)
CRT_BEGIN(SiftStatus sift_crt_pg_update_reads(Relation p0, void *p1, void *p2, int64 i0, SiftErrBuf *err))
	CrtReads st = {p1, (int) i0, p2};
	sift_meta_update(p0, apply_reads, &st);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_check_removable(void *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err))
	Relation idx = p0, heap = idx->rd_rel->relkind == RELKIND_INDEX ? sift_relation_get(idx->rd_index->indrelid) : idx;
	uint64 res = GlobalVisCheckRemovableFullXid(heap, FullTransactionIdFromU64(u0));
	if (heap != idx)
		RelationClose(heap);
	*out_ret = res;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_oldest_xid(void *p0, uint64 *out_ret, SiftErrBuf *err))
	Relation idx = p0, heap = idx->rd_rel->relkind == RELKIND_INDEX ? sift_relation_get(idx->rd_index->indrelid) : idx;
	uint64 res = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(heap)));
	if (heap != idx)
		RelationClose(heap);
	*out_ret = res;
CRT_END
extern SiftStatus sift_crt_pg_extend_batch(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_extend_batch(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY Buffer bufs[64];
		uint32 got = 0;
		ExtendBufferedRelBy(BMR_REL(p0), MAIN_FORKNUM, sift_maint_ring, EB_SKIP_EXTENSION_LOCK, (uint32) u0, bufs, &got);
		for (uint32 i = 0; i < got; i++)
			ReleaseBuffer(bufs[i]);
		*out_ret = got; CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_check_table(SiftCheck *p0, uint64 u0, SiftErrBuf *err), sift_tbl_check(p0, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_check_derived(SiftCheck *p0, uint64 u0, SiftErrBuf *err), sift_derived_check(p0, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_check_col(SiftCheck *p0, uint64 u0, uint64 u1, SiftErrBuf *err), sift_col_check(p0, (Oid) u0, u1 != 0);)
CRT_ACTION(SiftStatus sift_crt_pg_check_bm25(SiftCheck *p0, uint64 u0, uint64 u1, SiftErrBuf *err), sift_bm25_check(p0, (Oid) u0, u1 != 0);)
CRT_BEGIN(SiftStatus sift_crt_pg_register_worker(const char *p0, const char *p1, void *p2, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
	BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS | BGWORKER_BACKEND_DATABASE_CONNECTION | SIFT_BGW_INTERRUPTIBLE, .bgw_start_time = BgWorkerStart_RecoveryFinished, .bgw_restart_time = BGW_NEVER_RESTART, .bgw_library_name = "pg_sift", .bgw_function_name = "sift_worker_main", .bgw_main_arg = (Datum) u0};
	BackgroundWorkerHandle *h;
	snprintf(bw.bgw_name, BGW_MAXLEN, "sift %s %s", p0, p1);
	snprintf(bw.bgw_type, BGW_MAXLEN, "sift %s", p0);
	memcpy(bw.bgw_extra, p2, (size_t) u1);
	sift_bgw_stamp_build(&bw);
	*out_ret = RegisterDynamicBackgroundWorker(&bw, &h);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_check_maintain(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
	bool missing = false;
	if (pg_class_aclcheck_ext((Oid) u1, GetUserId(), ACL_MAINTAIN, &missing) == ACLCHECK_OK)
	{ *out_ret = 1; goto done; }
	*out_ret = missing ? (sift_rel_missing((Oid) u0), (uint64) 0) : 0;
done: ; CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_class_info(uint64 u0, uint64 u3, void **out_p0, uint64 *out_u1, uint64 *out_u2, uint64 *out_ret, SiftErrBuf *err))
	HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) u0));
	bool nl = true;
	if (!HeapTupleIsValid(t))
	{ *out_ret = 0; goto done; }
	*out_u1 = ((Form_pg_class) GETSTRUCT(t))->relam;
	*out_u2 = (uint8) ((Form_pg_class) GETSTRUCT(t))->relkind | ((uint64) (uint8) ((Form_pg_class) GETSTRUCT(t))->relpersistence << 8);
	if (u3)
		*out_p0 = (SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, &nl), nl ? NULL : DatumGetArrayTypePCopy(SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, &nl)));
	*out_ret = (ReleaseSysCache(t), (uint64) 1);
done: ; CRT_END
extern SiftStatus sift_crt_pg_index_list(Relation p0, void **out_p0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_index_list(Relation p0, void **out_p0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY List *ix = RelationGetIndexList(p0);
		int n = list_length(ix), j = 0;
		Oid *out = n > 0 ? palloc(sizeof(Oid) * (size_t) n) : NULL;
		foreach_oid(id, ix)
			out[j++] = id;
		*out_ret = (list_free(ix), *out_p0 = out, (uint64) n); CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_index_options(void *p0, void *p2, void **out_p1, void **out_p2, uint64 *out_u0, uint64 *out_ret, SiftErrBuf *err))
	Relation idx = p0;
	*out_ret = (*out_p1 = p2 ? (void *) idx->rd_indam->amoptions(PointerGetDatum(p2), false) : NULL, *out_p2 = idx->rd_options, *out_u0 = idx->rd_rel->relam, (uint64) sift_maint_options(idx)->enabled);
CRT_END
CRT_QUERY(uint64 sift_crt_pg_parent(MemoryContext p0), return (uint64) (uintptr_t) (p0->parent);)
CRT_QUERY(uint64 sift_crt_pg_first_child(MemoryContext p0), return (uint64) (uintptr_t) (p0->firstchild);)
CRT_QUERY(uint64 sift_crt_pg_next_child(MemoryContext p0), return (uint64) (uintptr_t) (p0->nextchild);)
CRT_QUERY(uint64 sift_crt_pg_context_name(MemoryContext p0), return (uint64) (uintptr_t) ((void *) p0->name);)
CRT_QUERY(uint64 sift_crt_pg_switch_context(MemoryContext p0), return (uint64) (uintptr_t) ((void *) MemoryContextSwitchTo(p0));)
CRT_QUERY(uint64 sift_crt_pg_track_lookup(void), return (SIFT_STEP(TRACKED_CONTEXT_LOOKUP), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_notices(void), return (sift_progress_notices && message_level_is_interesting(NOTICE));)
CRT_QUERY(bool sift_crt_pg_ctype_c(Oid collid), return sift_ctype_is_c(collid);)
CRT_QUERY(bool sift_crt_pg_deterministic(Oid collid), return (GetDatabaseEncoding() == PG_UTF8 && (pg_newlocale_from_collation(collid))->deterministic);)
CRT_QUERY(uint64 sift_crt_pg_mvcc(Snapshot p0), return (p0->snapshot_type == SNAPSHOT_MVCC);)
CRT_READ(uint64 sift_crt_pg_log_server(const char *p0))
	ereport(LOG_SERVER_ONLY, (errhidestmt(true), errhidecontext(true), errmsg_internal("%s", p0)));
	return 0;
}
CRT_READ(uint64 sift_crt_pg_log(const char *p0, const char *p1))
	ereport(LOG, (errmsg("%s", p0), p1 != NULL ? errhint("%s", p1) : 0));
	return 0;
}
CRT_QUERY(const char *sift_crt_pg_worker_type(void), return MyBgworkerEntry ? MyBgworkerEntry->bgw_type : NULL;)
CRT_QUERY(void sift_crt_pg_stamp_worker(BackgroundWorker *worker, const char *build), strlcpy(worker->bgw_extra + SIFT_BGW_BUILD_OFFSET, build, SIFT_DSM_CODE_ID_BYTES);)
CRT_QUERY(const char *sift_crt_pg_worker_build(void), return MyBgworkerEntry ? MyBgworkerEntry->bgw_extra + SIFT_BGW_BUILD_OFFSET : NULL;)
CRT_QUERY(bool sift_crt_pg_track_seal(const SiftMaintClaim *claim), return claim->kind == SIFT_MK_TRACK_SEAL;)
CRT_QUERY(uint64 sift_crt_pg_parallel_worker(void), return (uint64) IsParallelWorker();)
CRT_QUERY(uint64 sift_crt_pg_phase_count(void), return SIFT_PHASE_COUNT;)
CRT_QUERY(uint64 sift_crt_pg_resource_count(void), return SIFT_RESOURCE_COUNT;)
CRT_QUERY(uint64 sift_crt_pg_progress_slots(void), return (uint64) sift_limit(progress_slots, PROGRESS_SLOTS);)
CRT_QUERY(uint64 sift_crt_pg_bounds_version(void), return SIFT_BOUNDS_VERSION;)
CRT_QUERY(uint64 sift_crt_pg_bounds_digest(void), return (uint64) (uintptr_t) SIFT_BOUNDS_DIGEST;)
CRT_QUERY(uint64 sift_crt_pg_phases(void), return (uint64) (uintptr_t) sift_phases;)
CRT_QUERY(uint64 sift_crt_pg_resources(void), return (uint64) (uintptr_t) sift_resources;)
CRT_QUERY(uint64 sift_crt_pg_labels(void), return (uint64) (uintptr_t) crt_res_labels;)
CRT_QUERY(uint64 sift_crt_pg_agg_phase(void), return (uint64) SIFT_PHASE_agg_group_hash_admit;)
CRT_QUERY(uint64 sift_crt_pg_agg_resource(void), return (uint64) sift_resource_id(agg_group_hash_admit, grant_bytes, bytes);)
CRT_READ(uint64 sift_crt_pg_progress_mutant(void))
	SIFT_TEST_MUTANT(1, return 1);
	return 0;
}
CRT_READ(uint64 sift_crt_pg_read_usage(uint64 *p0, uint64 *p1))
	uint64 *io13 = p0;
	int idx = 0;
#define X(name) io13[idx++] = (uint64) pgBufferUsage.name;
	PROGRESS_BUFFERS(X)
#undef X
#define X(name) io13[idx++] = (uint64) pgWalUsage.name;
	PROGRESS_WAL(X)
#undef X
	*p1 = sift_xlog_pages_written;
	return 0;
}
CRT_READ(uint64 sift_crt_pg_relation_info(Relation p0, const void *p1))
	Relation r = p0;
	uint32 u[4] = {RelationGetRelid(r), r->rd_index ? r->rd_index->indrelid : RelationGetRelid(r), r->rd_locator.relNumber, r->rd_rel->relam};
	return (memcpy((void *) p1, u, sizeof(u)), memcpy((char *) p1 + 16, NameStr(r->rd_rel->relname), NAMEDATALEN), (uint64) 0);
}
CRT_READ(uint64 sift_crt_pg_dir_info(const void *p0, const void *p1))
	const SiftDirSnapshot *s = p0;
	uint64 o[5] = {(uint64) (uintptr_t) s->segs, ((uint64) (uint32) s->nchain << 32) | (uint32) s->nsegs, (uint64) (uintptr_t) s->chain, ((uint64) s->meta.high_water << 32) | s->version, s->meta.next_gen};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_QUERY(uint64 sift_crt_pg_memo_slot(void), return (uint64) SIFT_RING_SLOT(major_memo_ring, 16);)
CRT_QUERY(uint64 sift_crt_pg_meta_size(void), return (uint32) SIFT_META_BASE_SIZE;)
CRT_QUERY(uint64 sift_crt_pg_module_version(void), return (uint64) (uintptr_t) SIFT_MODULE_VERSION;)
CRT_QUERY(uint64 sift_crt_pg_memo_begin(void), return sift_catmemo_begin(&opclass_memo_ring);)
CRT_QUERY(uint64 sift_crt_pg_opclass_slot(void), return (uint64) SIFT_CATMEMO_SLOT(opclass_memo_ring, 8);)
CRT_QUERY(uint64 sift_crt_pg_memo_valid(const uint64 *p0), return (uint64) sift_catmemo_valid(&opclass_memo_ring, *p0);)
CRT_READ(uint64 sift_crt_pg_locator(Relation p0, const void *p1))
	Relation r = p0;
	uint32 o[5] = {RelationGetRelid(r), r->rd_locator.spcOid, r->rd_locator.dbOid, r->rd_locator.relNumber, (uint8) r->rd_rel->relkind | ((uint32) (uint8) r->rd_rel->relpersistence << 8) | ((uint32) RELKIND_HAS_STORAGE(r->rd_rel->relkind) << 16)};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_QUERY(uint64 sift_crt_pg_explain_text_format(ExplainState *p0), return (p0->format == EXPLAIN_FORMAT_TEXT);)
CRT_QUERY(uint64 sift_crt_pg_verbose(ExplainState *p0), return p0->verbose;)
CRT_READ(uint64 sift_crt_pg_explain_state(ExplainState *p0))
#if PG_VERSION_NUM >= 180000
	return (GetExplainExtensionState(p0, sift_r3_explain_ext_id) != NULL);
#else
	return 0;
#endif
}
extern uint64 sift_crt_pg_take_refusals(void **p0);
uint64 sift_crt_pg_take_refusals(void **p0)
{
	List *ns = agg_explain_take();
		int n = list_length(ns), k = 0;
		SiftRefusalNote *out = n > 0 ? palloc(sizeof(SiftRefusalNote) * (size_t) n) : NULL;
		foreach_ptr(SiftRefusalNote, p, ns)
			out[k++] = *p;
		return (*p0 = out, (uint64) n);
}
CRT_READ(uint64 sift_crt_pg_plan_index(const PlanState *p0))
	const Plan *p = p0->plan;
	return IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid : IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : IsA(p, BitmapIndexScan) ? ((const BitmapIndexScan *) p)->indexid : InvalidOid;
}
extern uint64 sift_crt_pg_lock_held(void);
uint64 sift_crt_pg_lock_held(void)
{
	if (InterruptHoldoffCount > 0) return 1;
	for (int i = 0; i < NUM_LOCK_PARTITIONS; i++) {
		dlist_iter it;
		dlist_foreach(it, &MyProc->myProcLocks[i]) {
			const PROCLOCK *lk = dlist_container(PROCLOCK, procLink, it.cur);
			const LOCKTAG *tg = &lk->tag.myLock->tag;
			if (lk->holdMask && tg->locktag_type == LOCKTAG_ADVISORY && (tg->locktag_field4 == SIFT_PART_CHANGE || (tg->locktag_field4 == SIFT_PART_FLUSH && (lk->holdMask & LOCKBIT_ON(ExclusiveLock)))))
				return 1;
		}
	}
	return 0;
}
CRT_READ(uint64 sift_crt_pg_combiner_layout(const void *p0))
	size_t o[4] = {sizeof(SiftManifestCommitCombiner), offsetof(SiftManifestCommitCombiner, queues), sizeof(SiftCombQueue), offsetof(SiftManifestCommitCombiner, slots)};
	memcpy((void *) p0, o, sizeof(o));
	return 0;
}
CRT_QUERY(uint64 sift_crt_pg_lock_id(Relation p0, const void *p1), return (memcpy((void *) p1, &p0->rd_lockInfo.lockRelId, sizeof(LockRelId)), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_no_xmin(void), return (!TransactionIdIsValid(MyProc->xmin) || (MyProc->statusFlags & PROC_XMIN_FLAGS) != 0);)
CRT_QUERY(uint64 sift_crt_pg_cache_check(void), return (uint64) (uintptr_t) crt_cache_check;)
CRT_QUERY(uint64 sift_crt_pg_session_check(void), return (uint64) (uintptr_t) crt_session_build_check;)
CRT_QUERY(uint64 sift_crt_pg_planner(void), return (uint64) (uintptr_t) crt_entry_planner;)
CRT_QUERY(uint64 sift_crt_pg_rel_paths(void), return (uint64) (uintptr_t) crt_entry_rel_paths;)
CRT_QUERY(uint64 sift_crt_pg_join_paths(void), return (uint64) (uintptr_t) crt_entry_join_paths;)
CRT_QUERY(uint64 sift_crt_pg_upper_paths(void), return (uint64) (uintptr_t) crt_entry_upper_paths;)
CRT_QUERY(uint64 sift_crt_pg_executor_run(void), return (uint64) (uintptr_t) crt_entry_run;)
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_test_plan(void), return (uint64) (uintptr_t) crt_test_planner;)
#endif
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_census_run(void), return (uint64) (uintptr_t) crt_census_run;)
#endif
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_census_util(void), return (uint64) (uintptr_t) crt_census_util;)
#endif
extern uint64 sift_crt_pg_standby_xmin(void);
uint64 sift_crt_pg_standby_xmin(void)
{
	TransactionId oldest = InvalidTransactionId;
#ifdef SIFT_TESTING
		if (sift_test_cut_with_standby)
			return U64FromFullTransactionId(InvalidFullTransactionId);
#endif
		if (ReplicationSlotCtl != NULL && max_replication_slots > 0) {
			ReplicationSlot *slots = (ReplicationSlot *) ((char *) ReplicationSlotCtl + offsetof(ReplicationSlotCtlData, replication_slots));
			LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
			for (int i = 0; i < max_replication_slots; i++) {
				TransactionId xm;
				if (!slots[i].in_use || !SlotIsPhysical(&slots[i]))
					continue;
				SpinLockAcquire(&slots[i].mutex);
				xm = TransactionIdIsValid(slots[i].effective_xmin) ? slots[i].effective_xmin : slots[i].data.xmin;
				SpinLockRelease(&slots[i].mutex);
				if (TransactionIdIsValid(xm) && (!TransactionIdIsValid(oldest) || TransactionIdPrecedes(xm, oldest)))
					oldest = xm;
			}
			LWLockRelease(ReplicationSlotControlLock);
		}
		if (WalSndCtl != NULL && max_wal_senders > 0)
			for (int i = 0; i < max_wal_senders; i++) {
				WalSnd *w = &WalSndCtl->walsnds[i];
				pid_t pid;
				XLogRecPtr ap, rc;
				SpinLockAcquire(&w->mutex);
		pid = sift_standby_sender_active(w) ? w->pid : 0; ap = w->apply;
				rc = Max(w->write, w->flush);
				SpinLockRelease(&w->mutex);
				if (pid == 0 || (XLogRecPtrIsInvalid(ap) && !XLogRecPtrIsInvalid(rc)))
					continue;
				LWLockAcquire(ProcArrayLock, LW_SHARED); {
					PGPROC *pr = BackendPidGetProcWithLock(pid);
					if (pr != NULL && TransactionIdIsValid(pr->xmin) && (!TransactionIdIsValid(oldest) || TransactionIdPrecedes(pr->xmin, oldest)))
						oldest = pr->xmin;
				}
				LWLockRelease(ProcArrayLock);
			}
		return TransactionIdIsValid(oldest) ? U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), oldest)) : U64FromFullTransactionId(InvalidFullTransactionId);
}
CRT_READ(uint64 sift_crt_pg_can_interrupt(void))
	return (CritSectionCount == 0 && IsTransactionState()
#if PG_VERSION_NUM >= 180000
	&& (pgaio_my_backend == NULL || pgaio_my_backend->handed_out_io == NULL)
#endif
	);
}
CRT_QUERY(uint64 sift_crt_pg_dir_unlocked(void), return (SIFT_DIR_TEST_UNLOCKED(), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_barrier(SiftParBarrier *p0, void **p1), return (((p1)[0] = &p0->joined), ((p1)[1] = &p0->aborted), (uint64) 0);)
CRT_READ(void sift_crt_pg_error_context(const char *what, const char *name, bool segmented, uint64 segment))
	if (segmented)
		errcontext("sift %s \"%s\", segment %llu", what, name, (unsigned long long) segment);
	else
		errcontext("sift %s \"%s\"", what, name);
}
CRT_READ(uint64 sift_crt_pg_worker_context(const char *p0))
	errcontext("sift maintenance worker of index \"%s\"", p0);
	return 0;
}
