/*
 * host_pg/core_rt_pg.c - Irreducible PG leaf primitives, globals, PG_TRY hook
 * wrappers, and SQL trampolines (Part 1).
 */
#include "host_pg/ffi_pg.h"
#include "executor/instrument.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#include <stdarg.h>

#include "access/nbtxlog.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_control.h"
#include "catalog/pg_depend.h"
#include "commands/defrem.h"
#include "executor/spi.h"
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
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/manifest_combiner.h"
#include "core/owner_sql.h"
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
typedef struct SiftCrtLeafArgs
{
	void	   *p[8];
	uint64		u[6];
	int64		i[4];
	uint64		ret;
} SiftCrtLeafArgs;
typedef struct R3Hooks
{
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
typedef struct R3ResLabels
{
	const char *reduction, *role;
} R3ResLabels;
/* ---- Globals ---- */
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
static const R3ResLabels r3_res_labels[SIFT_RESOURCE_COUNT] = {
#define X(key, phase, unit, kind, reduction, role, ...) [SIFT_RESOURCE_##key] = {#reduction, #role},
	SIFT_RESOURCES(X)
#undef X
};
extern uint64 sift_crt_leaf_op_ext(uint32 op, SiftCrtLeafArgs *a);
extern uint64 sift_crt_leaf_query_ext(uint32 op, const void *p0, const void *p1, int64 i0);
extern uint64 sift_crt_cb(uint32 id, void *p0, void *p1, int64 i0, int64 i1);
extern SiftStatus sift_crt_sql_fn(uint32 id, FunctionCallInfo fc, Datum *out_d, bool *out_null, SiftErrBuf *err);
/* ---- Preserved cross-module C leaf symbols ---- */
#define R3_TRY_L(proto, e, body) extern proto; proto { SiftStatus st; SIFT_HOST_TRY(e, st) { body; } SIFT_HOST_CATCH(); return st; }
#define R3_L(proto, body) extern proto; proto { body; }
R3_L(const char *sift_r3_host_rel_name(Relation r), return RelationGetRelationName(r))
R3_L(Oid sift_r3_host_rel_oid(Relation r), return RelationGetRelid(r))
R3_L(int64 sift_r3_host_now_us(void), return GetCurrentTimestamp())
R3_TRY_L(SiftStatus sift_r3_host_check_interrupts(SiftErrBuf *e), e, CHECK_FOR_INTERRUPTS())
R3_TRY_L(SiftStatus sift_r3_host_alloc_exact_cx(MemoryContext p, const char *n, MemoryContext *o, SiftErrBuf *e), e, *o = AllocSetContextCreateInternal(p, n, 0, SIFT_MEM_EXACT_BLOCK, SIFT_MEM_EXACT_BLOCK))
R3_TRY_L(SiftStatus sift_r3_host_cache_create_child(MemoryContext p, const char *n, MemoryContext *o, SiftErrBuf *e), e, *o = AllocSetContextCreateInternal(p, n, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX))
R3_L(Size sift_r3_host_mcxt_allocated(MemoryContext cx, bool rec), return MemoryContextMemAllocated(cx, rec))
R3_L(MemoryContext sift_r3_host_mcxt_chunk_ctx(void *ptr), return GetMemoryChunkContext(ptr))
R3_L(uint64 sift_r3_host_read_next_fxid(void), return U64FromFullTransactionId(ReadNextFullTransactionId()))
R3_L(bool sift_r3_host_recovery_in_progress(void), return RecoveryInProgress())
R3_L(void sift_par_host_pfree(void *p), if (p) pfree(p))
#ifndef SIFT_TEST_CHECK_H
R3_L(MemoryContext sift_shm_create_context(const char *name), return AllocSetContextCreateInternal(TopMemoryContext, name, ALLOCSET_SMALL_SIZES))
#endif
/* ---- Subxact PG_TRY & varargs warning leaves ---- */
ErrorData *
sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags)
{
	const MemoryContext old_cx = CurrentMemoryContext, target = err_cx ? err_cx : old_cx;
	const ResourceOwner old_owner = CurrentResourceOwner;
	SiftFfiFrame *const saved_ffi_top = sift_ffi_top;
	ErrorData *volatile e = NULL;
	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(run_cx ? run_cx : old_cx);
	SIFT_PG_TRY_QUIET();
	{
		fn(arg);
		if (flags & SIFT_SUBXACT_ROLLBACK)
			RollbackAndReleaseCurrentSubTransaction();
		else
			ReleaseCurrentSubTransaction();
	}
	SIFT_PG_CATCH_QUIET();
	{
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
sift_subxact_warn_free(ErrorData *e, const char *fmt, ...)
{
	va_list		args;
	char		msg[256];
	(void) sift_damage_caught(e);
	va_start(args, fmt);
	vsnprintf(msg, sizeof(msg), fmt, args);
	va_end(args);
	ereport(WARNING, (errmsg("%s", msg), errdetail("%s: %s%s%s", unpack_sql_state(e->sqlerrcode), e->message, e->detail != NULL ? ": " : "", e->detail != NULL ? e->detail : "")));
	FreeErrorData(e);
}
/* ---- Irreducible PG_TRY / GUC / AST-walker hook wrappers ---- */
static bool
r3_cache_check(int *nv pg_attribute_unused(), void **ex, GucSource src)
{
	bool *p = guc_malloc(LOG, sizeof(bool));
	if (p == NULL)
		return false;
	*p = (src != PGC_S_DEFAULT);
	*ex = p;
	return true;
}
static bool
r3_session_build_check(char **nv pg_attribute_unused(), void **ex pg_attribute_unused(), GucSource src)
{
	return (src == PGC_S_DEFAULT || src == PGC_S_OVERRIDE) ? true : (GUC_check_errdetail("pg_sift sets it to the build the session loaded."), false);
}
#ifdef SIFT_TESTING
#define R3_CENSUS_WRAP(fn, sig, prev, std, ca, qexpr) static void fn sig { PG_TRY(); { sift_crt_cb(7, NULL, NULL, 0, 0); if (prev) prev ca; else std ca; } PG_CATCH(); { sift_crt_cb(7, NULL, NULL, 1, 0); PG_RE_THROW(); } PG_END_TRY(); sift_crt_cb(7, (void *) (qexpr), NULL, 2, 0); }
R3_CENSUS_WRAP(r3_census_run, (SIFT_RUN_PARAMS), sift_r3_census_prev_run, standard_ExecutorRun, (SIFT_RUN_ARGS), qd->sourceText)
R3_CENSUS_WRAP(r3_census_util, (PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext ctx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc), sift_r3_census_prev_util, standard_ProcessUtility, (ps, q, ro, ctx, p, e, d, qc), q)
#endif
static bool
r3_plain_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Const) || IsA(n, Param))
		return false;
	if ((IsA(n, FuncExpr) && ((const FuncExpr *) n)->funcid >= FirstNormalObjectId) ||
		((IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) && ((const OpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, Aggref) && ((const Aggref *) n)->aggfnoid >= FirstNormalObjectId) ||
		(IsA(n, WindowFunc) && ((const WindowFunc *) n)->winfnoid >= FirstNormalObjectId))
		return true;
	if (IsA(n, RowCompareExpr))
	{
		foreach_oid(opno, ((const RowCompareExpr *) n)->opnos)
			if (opno >= FirstNormalObjectId)
				return true;
	}
	if (IsA(n, RangeTblEntry))
		return ((const RangeTblEntry *) n)->rtekind == RTE_RELATION && (!sift_crt_cb(8, NULL, NULL, ((const RangeTblEntry *) n)->relid, 0) || ((const RangeTblEntry *) n)->tablesample != NULL || ((const RangeTblEntry *) n)->securityQuals != NIL);
	return IsA(n, Query) ? query_tree_walker((Query *) n, r3_plain_walker, ctx, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES) : expression_tree_walker(n, r3_plain_walker, ctx);
}
static PlannedStmt *
r3_entry_planner(SIFT_PLANNER_PARAMS)
{
	bool		prev = sift_r3_plan_bypass, bypass;
	PlannedStmt *stmt;
	if (!sift_db_has_extension())
		return sift_r3_before_hooks.planner ? sift_r3_before_hooks.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
	bypass = !(sift_explain_refusals || sift_store_ops_any_am() || parse->utilityStmt != NULL) && !query_tree_walker(parse, r3_plain_walker, NULL, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
	sift_r3_plan_bypass = bypass;
	if (!bypass)
		sift_meta_plan_cache_begin();
	PG_TRY();
	{
		stmt = bypass ? (sift_r3_before_hooks.planner ? sift_r3_before_hooks.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse))) : sift_r3_sift_hooks.planner(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		if (!bypass)
			sift_meta_plan_cache_end();
		sift_r3_plan_bypass = prev;
	}
	PG_END_TRY();
	return stmt;
}
#ifdef SIFT_TESTING
static PlannedStmt *
r3_test_planner(SIFT_PLANNER_PARAMS)
{
	SiftPlanWork w = {0}, *parent = sift_plan_work;
	PlannedStmt *stmt;
	sift_plan_work = &w;
	PG_TRY();
	{
		stmt = r3_entry_planner(SIFT_PLANNER_ARGS(parse));
		sift_r3_last_work = w;
	}
	PG_FINALLY();
	{
		sift_plan_work = parent;
	}
	PG_END_TRY();
	return stmt;
}
#endif
#define R3_GLOB_HOOK(fn, fld, prm, ca) static void fn prm { if (!sift_r3_plan_bypass && sift_db_has_extension()) { sift_meta_plan_cache_begin_glob(r->glob); PG_TRY(); { sift_r3_sift_hooks.fld ca; } PG_FINALLY(); { sift_meta_plan_cache_end_glob(true); } PG_END_TRY(); } else if (sift_r3_before_hooks.fld) sift_r3_before_hooks.fld ca; }
R3_GLOB_HOOK(r3_entry_rel_paths, rel_paths, (PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte), (r, rel, rti, rte))
R3_GLOB_HOOK(r3_entry_join_paths, join_paths, (PlannerInfo *r, RelOptInfo *j, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *e), (r, j, o, i, jt, e))
R3_GLOB_HOOK(r3_entry_upper_paths, upper_paths, (PlannerInfo *r, UpperRelationKind s, RelOptInfo *i, RelOptInfo *o, void *e), (r, s, i, o, e))
#if PG_VERSION_NUM < 190000
static void r3_entry_rel_info(PlannerInfo *root, Oid relid, bool inh, RelOptInfo *rel)
{
	get_relation_info_hook_type fp = (!sift_r3_plan_bypass && sift_db_has_extension()) ? sift_r3_sift_hooks.rel_info : sift_r3_before_hooks.rel_info;
	if (fp)
		fp(root, relid, inh, rel);
}
#else
static void r3_entry_simple_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte)
{
	build_simple_rel_hook_type fp = (!sift_r3_plan_bypass && sift_db_has_extension()) ? sift_r3_sift_hooks.simple_rel : sift_r3_before_hooks.simple_rel;
	if (fp)
		fp(root, rel, rte);
}
#endif
void sift_r3_pg_rel_info_hook_sync(bool end)
{
#if PG_VERSION_NUM < 190000
	if (!end)
		sift_r3_before_hooks.rel_info = get_relation_info_hook;
	else if ((sift_r3_sift_hooks.rel_info = get_relation_info_hook) != sift_r3_before_hooks.rel_info)
		get_relation_info_hook = r3_entry_rel_info;
#else
	if (!end)
		sift_r3_before_hooks.simple_rel = build_simple_rel_hook;
	else if ((sift_r3_sift_hooks.simple_rel = build_simple_rel_hook) != sift_r3_before_hooks.simple_rel)
		build_simple_rel_hook = r3_entry_simple_rel;
#endif
}
static void
r3_entry_run(SIFT_RUN_PARAMS)
{
	if (!sift_db_has_extension())
	{
		if (sift_r3_before_hooks.run)
			sift_r3_before_hooks.run(SIFT_RUN_ARGS);
		else
			standard_ExecutorRun(SIFT_RUN_ARGS);
	}
	else if (count == 0 && !sift_agg_fuse_run_active())
		sift_r3_sift_hooks.run(SIFT_RUN_ARGS);
	else
	{
		SiftAggFuseRunScope sc;
		sift_agg_fuse_run_enter(&sc, qd ? qd->estate : NULL, count != 0);
		PG_TRY();
		{
			sift_r3_sift_hooks.run(SIFT_RUN_ARGS);
		}
		PG_FINALLY();
		{
			sift_agg_fuse_run_leave(&sc);
		}
		PG_END_TRY();
	}
}
PGDLLEXPORT void
sift_worker_main(Datum main_arg)
{
	SiftWorkerMain fn = (SiftWorkerMain) (uintptr_t) sift_crt_cb(12, MyBgworkerEntry->bgw_extra, NULL, 0, 0);
	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	BackgroundWorkerInitializeConnectionByOid(*(const Oid *) MyBgworkerEntry->bgw_extra, InvalidOid, 0);
	sift_crt_cb(13, MyBgworkerEntry->bgw_type, MyBgworkerEntry->bgw_name, 0, 0);
	SIFT_INVARIANT(fn != NULL, "sift: no main for worker");
	fn(main_arg);
}
#define R3_SQL(fn, id) PG_FUNCTION_INFO_V1(fn); extern PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS); PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { Datum d = 0; bool n = false; SIFT_RS_CALL(NULL, sift_crt_sql_fn(id, fcinfo, &d, &n, &_sift_eb)); if (n) PG_RETURN_NULL(); return d; }
R3_SQL(sift_resource_usage, 0)
R3_SQL(sift_resource_bounds, 1)
R3_SQL(sift_progress_rows, 2)
R3_SQL(sift_scope_refresh_as_owner, 3)
R3_SQL(sift_in_follow_refresh, 4)
R3_SQL(sift_check_raise, 5)
R3_SQL(sift_check_one, 6)
#ifdef SIFT_TESTING
R3_SQL(sift_test_progress_frames, 7)
R3_SQL(sift_test_limits, 8)
R3_SQL(sift_test_xact_dispatches, 9)
R3_SQL(sift_test_plan_work, 10)
#endif
static bool
r3_fl_visit(BlockNumber blk, const SiftFreeListData *fl, void *arg)
{
	return ((bool (*)(BlockNumber, const SiftFreeExtent *, uint32, void *)) ((void **) arg)[0])(blk, fl->ext, fl->n, ((void **) arg)[1]);
}
static void
r3_cb_wrap(void *arg)
{
	((void **) arg)[1] = (void *) (uintptr_t) sift_crt_cb((uint32) (uintptr_t) ((void **) arg)[2], ((void **) arg)[0], ((void **) arg)[3], 0, 0);
}
static bool
r3_mut_wrap(SiftMetaPageData *m, void *arg)
{
	void **s = arg;
	return sift_crt_cb((uint32) (uintptr_t) s[0], m, s[1], (int64) (intptr_t) s[2], (int64) (intptr_t) s[3]) != 0;
}
/* ---- Part 1 Throwing Leaf Dispatcher (op < 200) ---- */
static uint64
crt_op_run(uint32 op, SiftCrtLeafArgs *a)
{
	switch (op)
	{
		case 4: return (uint64) (uintptr_t) (a->i[0] == 0 ? MemoryContextAlloc(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, a->u[0]) : a->i[0] == 1 ? MemoryContextAllocZero(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, a->u[0]) : a->i[0] == 2 ? (a->p[1] ? repalloc_huge(a->p[1], a->u[0]) : MemoryContextAllocHuge((MemoryContext) a->p[0], a->u[0])) : a->i[0] == 3 ? MemoryContextAllocAligned(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, a->u[0], a->u[1], (int) a->u[2]) : a->i[0] == 4 ? repalloc(a->p[0], a->u[0]) : a->i[0] == 5 ? (void *) pstrdup((const char *) a->p[0]) : MemoryContextAlloc(GetMemoryChunkContext(a->p[0]), a->u[0]));
		case 10: return (uint64) (uintptr_t) (a->i[0] == 1 ? GenerationContextCreate((MemoryContext) a->p[0], (const char *) a->p[1], SIFT_MEM_INIT_BLOCK, SIFT_MEM_GEN_BLOCK, SIFT_MEM_MAX_BLOCK) : a->i[0] == 2 ? AllocSetContextCreate(TopMemoryContext, "SiftBackendCacheContext", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX) : a->i[0] == 3 ? AllocSetContextCreateInternal((MemoryContext) a->p[0], (const char *) a->p[1], ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX) : AllocSetContextCreateInternal(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (const char *) a->p[1], SIFT_MEM_INIT_BLOCK, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK));
		case 14:
			{
				MemoryContextCounters st = {0};
				MemoryContext cx = SlabContextCreate(TopMemoryContext, "SiftCacheBudgetTrack", 2048, a->u[0]);
				MemoryContextMemConsumed(cx, &st);
				a->u[1] = st.totalspace - MemoryContextMemAllocated(cx, false);
				return (uint64) (uintptr_t) cx;
			}
		case 15: return a->i[0] == 0 ? (uint64) (uintptr_t) bms_add_member((Bitmapset *) a->p[0], (int) a->u[0]) : a->i[0] == 1 ? ((const SiftCacheKind *) a->p[0])->oldest(((const SiftCacheKind *) a->p[0])->ctx) : a->i[0] == 2 ? ((const SiftCacheKind *) a->p[0])->evict_one(((const SiftCacheKind *) a->p[0])->ctx) : (sift_cache_kind_evict_all((const SiftCacheKind *) a->p[0]), (uint64) 0);
		case 19:
			{
				ResourceOwner *slot = a->p[0], old = CurrentResourceOwner;
				if (*slot == NULL)
					*slot = ResourceOwnerCreate(NULL, "sift_sortruns");
				CurrentResourceOwner = *slot;
				return (uint64) (uintptr_t) old;
			}
		case 20:
			{
				MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p[0]);
				BufFile *bf = BufFileCreateTemp(false);
				MemoryContextSwitchTo(old);
				return (uint64) (uintptr_t) bf;
			}
		case 21: return a->i[0] == 0 ? (BufFileSeekBlock((BufFile *) a->p[0], a->i[1]), (uint64) 0) : a->i[0] == 1 ? (uint64) (uintptr_t) quote_qualified_identifier(sift_extension_any_held() ? NULL : get_namespace_name(RelationGetNamespace((Relation) a->p[0])), RelationGetRelationName((Relation) a->p[0])) : a->i[0] == 2 ? (InitMaterializedSRF((FunctionCallInfo) a->p[0], 0), (uint64) (uintptr_t) ((FunctionCallInfo) a->p[0])->resultinfo) : a->i[0] == 3 ? (tuplestore_putvalues(((ReturnSetInfo *) a->p[0])->setResult, ((ReturnSetInfo *) a->p[0])->setDesc, (Datum *) a->p[1], (bool *) a->p[2]), (uint64) 0) : a->i[0] == 4 ? (uint64) (uintptr_t) relation_open(sift_rel_must_exist((Oid) a->u[0]), AccessShareLock) : a->i[0] == 5 ? (PopActiveSnapshot(), CommitTransactionCommand(), (uint64) 0) : a->i[0] == 6 ? (uint64) (uintptr_t) palloc_aligned(SW_BATCH_PAGES * sizeof(PGIOAlignedBlock), PG_IO_ALIGN_SIZE, 0) : a->i[0] == 7 ? (uint64) (uintptr_t) read_stream_begin_relation((int) a->u[0], (BufferAccessStrategy) a->p[1], (Relation) a->p[0], MAIN_FORKNUM, (ReadStreamBlockNumberCB) a->p[2], a->p[3], (size_t) a->u[1]) : a->i[0] == 8 ? GetDefaultOpClass((Oid) a->u[0], BTREE_AM_OID) : a->i[0] == 9 ? (uint64) (int) ExtendBufferedRelTo(BMR_REL((Relation) a->p[0]), MAIN_FORKNUM, (BufferAccessStrategy) a->p[1], 0, (BlockNumber) a->u[0], RBM_ZERO_AND_LOCK) : (((SiftCheckStep) a->p[0])(a->p[1]), (uint64) 0);
		case 25: return (uint64) (a->i[0] == 1 ? (a->u[0] <= PG_INT64_MAX ? NumericGetDatum(int64_to_numeric(a->u[0])) : DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, a->u[0])), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))) : a->i[0] == 2 ? DirectFunctionCall2Coll(text_to_array, C_COLLATION_OID, CStringGetTextDatum((const char *) a->p[0]), CStringGetTextDatum(",")) : a->i[0] == 3 ? DirectFunctionCall2(numeric_sub, (Datum) a->u[0], (Datum) a->u[1]) : a->i[0] == 4 ? DirectFunctionCall3(numeric_in, CStringGetDatum((const char *) a->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)) : a->i[0] == 5 ? sift_result_row((FunctionCallInfo) a->p[0], (Datum *) a->p[1], (bool *) a->p[2]) : CStringGetTextDatum((const char *) a->p[0]));
		case 33:
			if (a->i[0] == 5)
			{
				double fv;
				memcpy(&fv, &a->u[0], sizeof(fv));
				ExplainPropertyFloat((const char *) a->p[1], (const char *) a->p[2], fv, (int) a->i[1], (ExplainState *) a->p[0]);
				return 0;
			}
			return a->i[0] == 0 ? (ExplainOpenGroup((const char *) a->p[1], (const char *) a->p[2], a->u[0] != 0, (ExplainState *) a->p[0]), (uint64) 0) : a->i[0] == 1 ? (ExplainCloseGroup((const char *) a->p[1], (const char *) a->p[2], a->u[0] != 0, (ExplainState *) a->p[0]), (uint64) 0) : a->i[0] == 2 ? (ExplainPropertyText((const char *) a->p[1], (const char *) a->p[2], (ExplainState *) a->p[0]), (uint64) 0) : a->i[0] == 3 ? (ExplainPropertyInteger((const char *) a->p[1], (const char *) a->p[2], a->i[1], (ExplainState *) a->p[0]), (uint64) 0) : (ExplainPropertyUInteger((const char *) a->p[1], (const char *) a->p[2], a->u[0], (ExplainState *) a->p[0]), (uint64) 0);
		case 39: return a->i[0] == 0 ? (sift_bm25_stats((Relation) a->p[0], (SiftIndexStats *) a->p[1]), (uint64) 0) : a->i[0] == 1 ? (sift_f2_index_stats((Relation) a->p[0], (SiftIndexStats *) a->p[1]), (uint64) 0) : a->i[0] == 2 ? (sift_col_stats((Relation) a->p[0], (SiftIndexStats *) a->p[1]), (uint64) 0) : (uint64) (uintptr_t) index_open((Oid) a->u[0], (LOCKMODE) a->i[1]);
		case 40:
			{
				const SiftInspectOps *ops = sift_meta_inspect_ops(sift_meta_peek_format((Relation) a->p[0]), false);
				*(SiftBoundValue *) a->p[2] = ops ? sift_bound_value(ops->progress_total((Relation) a->p[0], strcmp((const char *) a->p[1], "promote") == 0)) : sift_bound_unknown();
				return 0;
			}
		case 42:
#ifdef SIFT_TESTING
			if (a->i[0] == 0)
				sift_test_wait((int) a->i[1]);
			else if (a->i[0] == 1)
				SIFT_TEST_GATE(sift_test_check_gate, 19);
			else if (a->i[0] == 2)
				sift_test_phase_wait(a->i[1] ? SIFT_TEST_PHASE_SRUN_MERGE : SIFT_TEST_PHASE_SRUN_WRITE);
			else if (sift_test_disk_blocks > 0 && (BlockNumber) a->u[0] > (BlockNumber) sift_test_disk_blocks)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: no space left on device"))); /* check-errors: allow */
#endif
			return 0;
		case 44:
			ereport(NOTICE, (errmsg("%s", (const char *) a->p[0])));
			return 0;
		case 45:
			{
				HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u[0]));
				bool ok = HeapTupleIsValid(tup) && ((Form_pg_class) GETSTRUCT(tup))->relfilenode == (RelFileNumber) a->u[1];
				if (HeapTupleIsValid(tup))
					ReleaseSysCache(tup);
				return ok;
			}
		case 50:
			{
				Buffer mb = lock_meta((Relation) a->p[0], BUFFER_LOCK_SHARE);
				BlockNumber hwm = META(BufferGetPage(mb))->high_water;
				if (a->p[1] != NULL)
				{
					void *w[2] = {a->p[1], a->p[2]};
					sift_freelist_walk((Relation) a->p[0], mb, r3_fl_visit, w);
				}
				UnlockReleaseBuffer(mb);
				return hwm;
			}
		case 51:
			{
				bool held = a->i[1] == 1 && a->i[0] != 0;
				Buffer buf = held ? (Buffer) a->i[0] : a->i[1] == 1 ? ReadBufferExtended((Relation) a->p[0], MAIN_FORKNUM, (BlockNumber) a->u[0], RBM_NORMAL, NULL) : read_locked((Relation) a->p[0], (BlockNumber) a->u[0], BUFFER_LOCK_SHARE);
				Page pg;
				if (a->i[1] == 1 && !held)
					LockBuffer(buf, BUFFER_LOCK_SHARE);
				pg = BufferGetPage(buf);
				if (a->i[1] == 1)
				{
					a->u[0] = PageIsNew(pg);
					a->u[1] = a->u[0] ? 0 : sift_page_layout_ok(pg);
					a->u[2] = a->u[1] ? SiftPageGetOpaque(pg)->type : 0;
					a->u[3] = a->u[1] ? SiftPageGetUsed(pg) : 0;
					if (a->u[3] > 0 && a->p[1] != NULL)
						memcpy(a->p[1], SiftPageGetData(pg), Min(a->u[3], SIFT_PAGE_PAYLOAD));
				}
				else
				{
					sift_store_check_page((Relation) a->p[0], buf, (SiftPageType) a->i[0], a->u[1]);
					a->u[2] = SiftPageGetUsed(pg);
					memcpy(a->p[1], SiftPageGetData(pg), Min(a->u[2], SIFT_PAGE_PAYLOAD));
				}
				if (!held)
					UnlockReleaseBuffer(buf);
				return 0;
			}
		case 55: return a->i[0] == 0 ? sift_store_removable((Relation) a->p[0], FullTransactionIdFromU64(a->u[0])) : a->i[0] == 1 ? RelationGetNumberOfBlocks((Relation) a->p[0]) : (((SiftExtentVisit) a->p[0])(a->p[1], (const char *) a->p[2], a->u[0], (BlockNumber) a->u[1], a->u[2], a->u[3] != 0), (uint64) 0);
		case 56:
			if (a->i[0] == 1)
			{
				bool lk = true;
				SIFT_TEST_MUTANT(4, lk = false);
				if (lk)
					LockPage((Relation) a->p[0], SIFT_MAINT_LOCK_BLKNO, ShareLock);
			}
			return (uint64) (uintptr_t) sift_dir_read((Relation) a->p[0]);
		case 63: return a->i[0] == 0 ? (sift_col_meta_note_failure((Relation) a->p[0], (const ErrorData *) a->p[1]), (uint64) 0) : a->i[0] == 1 ? (uint64) (int) sift_col_f1_track_step((Relation) a->p[0]) : a->i[0] == 2 ? (uint64) (int) sift_f2_maint_step((Relation) a->p[0], (const SiftMaintClaim *) a->p[1]) : a->i[0] == 3 ? sift_f2_quarantine_info((Relation) a->p[0], (int *) a->p[1], (char *) a->p[2], a->u[0]) : a->i[0] == 4 ? (sift_f2_rescan_rel((Relation) a->p[0]), (uint64) 0) : a->i[0] == 5 ? (sift_derived_request((Relation) a->p[0]), (uint64) 0) : (sift_maint_request_worker((Relation) a->p[0], a->u[0] ? SIFT_WK_COL_MAINT : SIFT_WK_BM25_MAINT), (uint64) 0);
		case 72:
			{
				void *st[4] = {a->p[0], NULL, (void *) (uintptr_t) a->u[0], a->p[1]};
				ErrorData *e = sift_run_in_subxact(r3_cb_wrap, st, NULL, (MemoryContext) a->p[2], (int) a->i[0]);
				a->p[3] = e;
				a->u[1] = (uint64) (uintptr_t) st[1];
				return e ? (uint64) e->sqlerrcode : 0;
			}
		case 88: return a->i[0] == 0 ? (sift_extlist_add((SiftExtentList *) a->p[0], (BlockNumber) a->u[0]), (uint64) 0) : a->i[0] == 1 ? (((SiftWriteBytes) a->p[0])(a->p[1], a->p[2], a->u[0]), (uint64) 0) : (sift_spool_write((SiftSpool *) a->p[0], a->p[1], a->u[0]), (uint64) 0);
		case 94:
			{
				void *per = NULL;
				Buffer b = read_stream_next_buffer((ReadStream *) a->p[0], a->u[0] ? &per : NULL);
				a->i[0] = b;
				if (a->u[0] && BufferIsValid(b))
					a->u[1] = *(uint32 *) per;
				return 0;
			}
		case 97:
			{
				instr_time t0, t1;
				if (a->u[1])
					INSTR_TIME_SET_CURRENT(t0);
				a->i[0] = ReadBufferExtended((Relation) a->p[0], MAIN_FORKNUM, (BlockNumber) a->u[0], RBM_NORMAL, sift_maint_ring);
				if (a->u[1])
				{
					INSTR_TIME_SET_CURRENT(t1);
					INSTR_TIME_SUBTRACT(t1, t0);
					a->u[2] = INSTR_TIME_GET_MICROSEC(t1);
				}
				return 0;
			}
		case 98:
			if (a->u[2])
				LockBuffer((Buffer) a->i[0], BUFFER_LOCK_SHARE);
			if (a->u[3])
				sift_store_check_page((Relation) a->p[0], (Buffer) a->i[0], (SiftPageType) a->i[1], a->u[0]);
			a->u[1] = SiftPageGetUsed(BufferGetPage((Buffer) a->i[0]));
			a->u[2] = BufferGetBlockNumber((Buffer) a->i[0]);
			return (uint64) (uintptr_t) SiftPageGetData(BufferGetPage((Buffer) a->i[0]));
		case 110:
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (long) a->i[0], (uint32) a->u[0]);
			ResetLatch(MyLatch);
			CHECK_FOR_INTERRUPTS();
			return 0;
		case 111:
			{
				char *low = str_tolower("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 26, (Oid) a->u[0]);
				bool ok = strcmp(low, "abcdefghijklmnopqrstuvwxyz") == 0;
				pfree(low);
				return ok;
			}
		case 113:
			{
				Relation idx = a->p[0];
				FullTransactionId h = FullTransactionIdFromU64(a->u[1]);
				xl_btree_reuse_page r = {.locator = idx->rd_locator, .block = (BlockNumber) a->u[0], .snapshotConflictHorizon = h};
				if (!sift_standby_conflicts || !FullTransactionIdIsValid(h) || !XLogStandbyInfoActive() || !RelationNeedsWAL(idx))
					return 0;
				XLogBeginInsert();
				XLogRegisterData((char *) &r, SizeOfBtreeReusePage);
				XLogInsert(RM_BTREE_ID, XLOG_BTREE_REUSE_PAGE);
				return 1;
			}
		case 114:
			{
				Relation idx = a->p[0];
				Buffer *b = a->p[1];
				Page *s = a->p[2];
				int n = (int) a->i[0];
				bool wal = RelationNeedsWAL(idx);
				for (int i = 0; i < n; i++)
					SIFT_INVARIANT(sift_page_layout_ok(s[i]), "sift: block %u is logged as a page that is not laid out as one of the index", BufferGetBlockNumber(b[i]));
				if (wal)
				{
					XLogEnsureRecordSpace(n - 1, 0);
					XLogBeginInsert();
				}
				START_CRIT_SECTION();
				for (int i = 0; i < n; i++)
				{
					memcpy(BufferGetPage(b[i]), s[i], BLCKSZ);
					MarkBufferDirty(b[i]);
					if (wal)
						XLogRegisterBuffer(i, b[i], REGBUF_FORCE_IMAGE | REGBUF_STANDARD);
				}
				if (wal)
				{
					XLogRecPtr lsn = XLogInsert(RM_XLOG_ID, XLOG_FPI);
					for (int i = 0; i < n; i++)
						PageSetLSN(BufferGetPage(b[i]), lsn);
				}
				END_CRIT_SECTION();
				sift_progress_build_pages(n);
				return 0;
			}
		case 117:
			{
				SiftDependScan *s = a->p[0];
				if (a->i[0] == 2)
				{
					systable_endscan(s->scan);
					table_close(s->catalog, AccessShareLock);
				}
				else if (a->i[0] == 0)
				{
					ScanKeyData k[2];
					bool d = a->u[2] != 0;
					s->dependents = d;
					s->catalog = table_open(DependRelationId, AccessShareLock);
					ScanKeyInit(&k[0], d ? Anum_pg_depend_refclassid : Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) a->u[0]));
					ScanKeyInit(&k[1], d ? Anum_pg_depend_refobjid : Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) a->u[1]));
					s->scan = systable_beginscan(s->catalog, d ? DependReferenceIndexId : DependDependerIndexId, true, NULL, 2, k);
				}
				else
					for (HeapTuple t; HeapTupleIsValid(t = systable_getnext(s->scan));)
					{
						Form_pg_depend d = (Form_pg_depend) GETSTRUCT(t);
						if ((s->dependents ? d->classid : d->refclassid) == RelationRelationId)
						{
							*(SiftDependEdge *) a->p[1] = s->dependents ? (SiftDependEdge) {d->objid, d->objsubid, d->refobjsubid, d->deptype} : (SiftDependEdge) {d->refobjid, d->refobjsubid, d->objsubid, d->deptype};
							return 1;
						}
					}
				return 0;
			}
		case 120:
			if (a->i[0] == 1)
			{
				bool nl = false;
				Datum d = GetAttributeByNum(DatumGetHeapTupleHeader((Datum) a->u[0]), 1, &nl);
				a->u[1] = nl;
				return (uint64) d;
			}
			{
				const SiftOwnerSql *q = a->p[0];
				Oid rel = (Oid) a->u[0], owner, uid;
				HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(rel));
				int sec, nest;
				bool pushed = !ActiveSnapshotSet();
				volatile bool spi = false;
				SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for relation %u", rel);
				owner = ((Form_pg_class) GETSTRUCT(tup))->relowner;
				ReleaseSysCache(tup);
				GetUserIdAndSecContext(&uid, &sec);
				SetUserIdAndSecContext(owner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
				nest = NewGUCNestLevel();
				RestrictSearchPath();
				if (pushed)
					PushActiveSnapshot(GetTransactionSnapshot());
				PG_TRY();
				{
					SPI_connect();
					spi = true;
					SIFT_INVARIANT(SPI_execute_with_args(q->sql, q->nargs, (Oid *) q->types, (Datum *) q->values, q->nulls, q->read_only, q->limit) == q->expect, "sift: could not run a statement as the owner of a relation: %s", q->sql);
					if (q->rows)
						q->rows(q->out);
				}
				PG_FINALLY();
				{
					if (spi)
						SPI_finish();
					if (pushed)
						PopActiveSnapshot();
					AtEOXact_GUC(false, nest);
					SetUserIdAndSecContext(uid, sec);
				}
				PG_END_TRY();
				return 0;
			}
		case 125:
			if (a->i[0] == 8)
			{
				LOCKTAG tag = sift_part_lock_tag(((Relation) a->p[0])->rd_lockInfo.lockRelId, (uint32) a->u[0], (SiftPartLockKind) a->i[1]);
				return LockAcquire(&tag, (LOCKMODE) a->i[2], false, a->u[1] != 0) != LOCKACQUIRE_NOT_AVAIL;
			}
			return a->i[0] == 0 ? (LWLockAcquire((LWLock *) a->p[0], (LWLockMode) a->i[1]), (uint64) 0) : a->i[0] == 1 ? (LockPage((Relation) a->p[0], SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock), (uint64) 0) : a->i[0] == 2 ? (LockRelationForExtension((Relation) a->p[0], ExclusiveLock), (uint64) 0) : a->i[0] == 3 ? ((void) sift_catalog(), (uint64) 0) : a->i[0] == 4 ? ((void) BarrierArriveAndWait(&((SiftParBarrier *) a->p[0])->barrier, (uint32) a->u[0]), (uint64) 0) : a->i[0] == 5 ? (ConditionVariableSleep(&((SiftParBarrier *) a->p[0])->joined_cv, (uint32) a->u[0]), (uint64) 0) : a->i[0] == 6 ? (WaitForParallelWorkersToFinish((ParallelContext *) a->p[0]), (uint64) 0) : (sift_error_rethrow((ErrorData *) a->p[0]), (uint64) 0);
		case 127: return ((bool (*)(Relation)) a->p[0])((Relation) a->p[1]);
		case 128:
			{
				void *st[4] = {(void *) (uintptr_t) a->u[0], a->p[1], (void *) (intptr_t) a->i[0], a->p[2]};
				sift_meta_update((Relation) a->p[0], r3_mut_wrap, st);
				return 0;
			}
		case 129:
			{
				Relation idx = a->p[0], heap = idx->rd_rel->relkind == RELKIND_INDEX ? sift_relation_get(idx->rd_index->indrelid) : idx;
				uint64 res = a->i[0] == 0 ? GlobalVisCheckRemovableFullXid(heap, FullTransactionIdFromU64(a->u[0])) : U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(heap)));
				if (heap != idx)
					RelationClose(heap);
				return res;
			}
		case 136:
			{
				Buffer bufs[64];
				uint32 got = 0;
				ExtendBufferedRelBy(BMR_REL((Relation) a->p[0]), MAIN_FORKNUM, sift_maint_ring, EB_SKIP_EXTENSION_LOCK, (uint32) a->u[0], bufs, &got);
				for (uint32 i = 0; i < got; i++)
					ReleaseBuffer(bufs[i]);
				return got;
			}
		case 141: return a->i[0] == 0 ? (sift_tbl_check((SiftCheck *) a->p[0], (Oid) a->u[0]), (uint64) 0) : a->i[0] == 1 ? (sift_derived_check((SiftCheck *) a->p[0], (Oid) a->u[0]), (uint64) 0) : a->i[0] == 2 ? (sift_col_check((SiftCheck *) a->p[0], (Oid) a->u[0], a->u[1] != 0), (uint64) 0) : (sift_bm25_check((SiftCheck *) a->p[0], (Oid) a->u[0], a->u[1] != 0), (uint64) 0);
		case 144:
			{
				BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS | BGWORKER_BACKEND_DATABASE_CONNECTION | SIFT_BGW_INTERRUPTIBLE, .bgw_start_time = BgWorkerStart_RecoveryFinished, .bgw_restart_time = BGW_NEVER_RESTART, .bgw_library_name = "pg_sift", .bgw_function_name = "sift_worker_main", .bgw_main_arg = (Datum) a->u[0]};
				BackgroundWorkerHandle *h;
				snprintf(bw.bgw_name, BGW_MAXLEN, "sift %s %s", (const char *) a->p[0], (const char *) a->p[1]);
				snprintf(bw.bgw_type, BGW_MAXLEN, "sift %s", (const char *) a->p[0]);
				memcpy(bw.bgw_extra, a->p[2], (size_t) a->u[1]);
				sift_bgw_stamp_build(&bw);
				return RegisterDynamicBackgroundWorker(&bw, &h);
			}
		case 161:
			if (a->i[0] == 1)
			{
				SharedInvalidationMessage *ms = NULL;
				bool init_f = false;
				int nm = xactGetCommittedInvalidationMessages(&ms, &init_f), k = 0;
				Oid *out = nm > 0 ? palloc(sizeof(Oid) * (size_t) nm) : NULL;
				for (int j = 0; j < nm; j++)
					if (ms[j].id == SHAREDINVALRELCACHE_ID && ms[j].rc.dbId == MyDatabaseId && OidIsValid(ms[j].rc.relId))
						out[k++] = ms[j].rc.relId;
				if (ms)
					pfree(ms);
				return (a->p[0] = out, (uint64) k);
			}
			if (a->i[0] == 2)
			{
				ScanKeyData k;
				SysScanDesc sc;
				HeapTuple t;
				uint64 *out = a->p[1];
				int n = 0;
				ScanKeyInit(&k, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) a->u[0]));
				sc = systable_beginscan((Relation) a->p[0], IndexIndrelidIndexId, true, SnapshotSelf, 1, &k);
				while (HeapTupleIsValid(t = systable_getnext(sc)) && n < (int) a->i[1])
				{
					Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
					out[n * 2] = ((uint64) ix->indislive << 32) | ix->indexrelid;
					out[n * 2 + 1] = HeapTupleHeaderGetXmin(t->t_data);
					n++;
				}
				return (systable_endscan(sc), (uint64) n);
			}
			if (a->i[0] == 3)
			{
				HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u[0]));
				bool nl = true;
				if (!HeapTupleIsValid(t))
					return 0;
				a->u[1] = ((Form_pg_class) GETSTRUCT(t))->relam;
				a->u[2] = (uint8) ((Form_pg_class) GETSTRUCT(t))->relkind | ((uint64) (uint8) ((Form_pg_class) GETSTRUCT(t))->relpersistence << 8);
				if (a->u[3])
					a->p[0] = (SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, &nl), nl ? NULL : DatumGetArrayTypePCopy(SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, &nl)));
				return (ReleaseSysCache(t), (uint64) 1);
			}
			if (a->i[0] == 4)
			{
				List *ix = RelationGetIndexList((Relation) a->p[0]);
				int n = list_length(ix), j = 0;
				Oid *out = n > 0 ? palloc(sizeof(Oid) * (size_t) n) : NULL;
				foreach_oid(id, ix)
					out[j++] = id;
				return (list_free(ix), a->p[0] = out, (uint64) n);
			}
			if (a->i[0] == 5)
			{
				Relation idx = a->p[0];
				return (a->p[1] = a->p[2] ? (void *) idx->rd_indam->amoptions(PointerGetDatum(a->p[2]), false) : NULL, a->p[2] = idx->rd_options, a->u[0] = idx->rd_rel->relam, (uint64) sift_maint_options(idx)->enabled);
			}
			{
				bool missing = false;
				if (pg_class_aclcheck_ext((Oid) a->u[1], GetUserId(), ACL_MAINTAIN, &missing) == ACLCHECK_OK)
					return 1;
				return missing ? (sift_rel_missing((Oid) a->u[0]), (uint64) 0) : 0;
			}
		default: return 0;
	}
}
extern SiftStatus sift_crt_leaf_op(uint32 op, SiftCrtLeafArgs *a, SiftErrBuf *err);
SiftStatus
sift_crt_leaf_op(uint32 op, SiftCrtLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		a->ret = op < 200 ? crt_op_run(op, a) : sift_crt_leaf_op_ext(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern uint64 sift_crt_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0);
uint64
sift_crt_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0)
{
	if (op >= 200)
		return sift_crt_leaf_query_ext(op, p0, p1, i0);
	switch (op)
	{
		case 1: return (uint64) (uintptr_t) (i0 == 0 ? ((MemoryContext) p0)->parent : i0 == 1 ? ((MemoryContext) p0)->firstchild : i0 == 2 ? ((MemoryContext) p0)->nextchild : i0 == 3 ? (void *) ((MemoryContext) p0)->name : i0 == 4 ? (void *) MemoryContextSwitchTo((MemoryContext) p0) : (void *) TopMemoryContext);
		case 11:
			if (i0 == 5 || i0 == 6)
			{
				if (i0 == 5)
					ereport(LOG_SERVER_ONLY, (errhidestmt(true), errhidecontext(true), errmsg_internal("%s", (const char *) p0)));
				else
					ereport(LOG, (errmsg("%s", (const char *) p0), p1 != NULL ? errhint("%s", (const char *) p1) : 0));
				return 0;
			}
			if (i0 == 7)
			{
				HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) (uintptr_t) p0));
				return HeapTupleIsValid(t) ? (*(char *) p1 = ((Form_pg_class) GETSTRUCT(t))->relkind, strlcpy((char *) p1 + 1, NameStr(((Form_pg_class) GETSTRUCT(t))->relname), NAMEDATALEN), ReleaseSysCache(t), (uint64) 1) : 0;
			}
			return i0 == 0 ? (SIFT_STEP(TRACKED_CONTEXT_LOOKUP), (uint64) 0) : i0 == 1 ? (sift_progress_notices && message_level_is_interesting(NOTICE)) : i0 == 2 ? sift_ctype_is_c((Oid) (uintptr_t) p0) : i0 == 3 ? (GetDatabaseEncoding() == PG_UTF8 && (pg_newlocale_from_collation((Oid) (uintptr_t) p0))->deterministic) : i0 == 4 ? (((Snapshot) p0)->snapshot_type == SNAPSHOT_MVCC) : (uint64) IsParallelWorker();
		case 15: return i0 == 0 ? SIFT_PHASE_COUNT : i0 == 1 ? SIFT_RESOURCE_COUNT : i0 == 2 ? (uint64) sift_limit(progress_slots, PROGRESS_SLOTS) : i0 == 3 ? SIFT_BOUNDS_VERSION : i0 == 4 ? (uint64) (uintptr_t) SIFT_BOUNDS_DIGEST : i0 == 5 ? (uint64) (uintptr_t) sift_phases : i0 == 6 ? (uint64) (uintptr_t) sift_resources : i0 == 7 ? (uint64) (uintptr_t) r3_res_labels : i0 == 8 ? (uint64) SIFT_PHASE_agg_group_hash_admit : (uint64) sift_resource_id(agg_group_hash_admit, grant_bytes, bytes);
		case 20:
			SIFT_TEST_MUTANT(1, return 1);
			return 0;
		case 28:
			{
				uint64 *io13 = (uint64 *) p0;
				int idx = 0;
#define X(name) io13[idx++] = (uint64) pgBufferUsage.name;
				PROGRESS_BUFFERS(X)
#undef X
#define X(name) io13[idx++] = (uint64) pgWalUsage.name;
				PROGRESS_WAL(X)
#undef X
				*(uint64 *) p1 = sift_xlog_pages_written;
				return 0;
			}
		case 29:
			{
				Relation r = (Relation) p0;
				uint32 u[4] = {RelationGetRelid(r), r->rd_index ? r->rd_index->indrelid : RelationGetRelid(r), r->rd_locator.relNumber, r->rd_rel->relam};
				return (memcpy((void *) p1, u, sizeof(u)), memcpy((char *) p1 + 16, NameStr(r->rd_rel->relname), NAMEDATALEN), (uint64) 0);
			}
		case 43:
			{
				const SiftDirSnapshot *s = p0;
				uint64 o[5] = {(uint64) (uintptr_t) s->segs, ((uint64) (uint32) s->nchain << 32) | (uint32) s->nsegs, (uint64) (uintptr_t) s->chain, ((uint64) s->meta.high_water << 32) | s->version, s->meta.next_gen};
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
			}
		case 47: return i0 == 0 ? (uint64) SIFT_RING_SLOT(major_memo_ring, 16) : i0 == 1 ? (uint32) SIFT_META_BASE_SIZE : i0 == 2 ? (uint64) (uintptr_t) SIFT_MODULE_VERSION : i0 == 3 ? sift_catmemo_begin(&opclass_memo_ring) : i0 == 4 ? (uint64) SIFT_CATMEMO_SLOT(opclass_memo_ring, 8) : (uint64) sift_catmemo_valid(&opclass_memo_ring, *(const uint64 *) p0);
		case 54:
			{
				Relation r = (Relation) p0;
				uint32 o[5] = {RelationGetRelid(r), r->rd_locator.spcOid, r->rd_locator.dbOid, r->rd_locator.relNumber, (uint8) r->rd_rel->relkind | ((uint32) (uint8) r->rd_rel->relpersistence << 8) | ((uint32) RELKIND_HAS_STORAGE(r->rd_rel->relkind) << 16)};
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
			}
		case 92:
			if (i0 == 4)
			{
				const Plan *p = ((const PlanState *) p0)->plan;
				return IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid : IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : IsA(p, BitmapIndexScan) ? ((const BitmapIndexScan *) p)->indexid : InvalidOid;
			}
			if (i0 == 3)
			{
				List *ns = agg_explain_take();
				int n = list_length(ns), k = 0;
				SiftRefusalNote *out = n > 0 ? palloc(sizeof(SiftRefusalNote) * (size_t) n) : NULL;
				foreach_ptr(SiftRefusalNote, p, ns)
					out[k++] = *p;
				return (*(void **) p0 = out, (uint64) n);
			}
			return i0 == 0 ? (((ExplainState *) p0)->format == EXPLAIN_FORMAT_TEXT) : i0 == 1 ? ((ExplainState *) p0)->verbose :
#if PG_VERSION_NUM >= 180000
				(GetExplainExtensionState((ExplainState *) p0, sift_r3_explain_ext_id) != NULL);
#else
				0;
#endif
		case 121:
			if (i0 == 1)
			{
				size_t o[4] = {sizeof(SiftManifestCommitCombiner), offsetof(SiftManifestCommitCombiner, queues), sizeof(SiftCombQueue), offsetof(SiftManifestCommitCombiner, slots)};
				memcpy((void *) p0, o, sizeof(o));
				return 0;
			}
			if (InterruptHoldoffCount > 0)
				return 1;
			for (int i = 0; i < NUM_LOCK_PARTITIONS; i++)
			{
				dlist_iter it;
				dlist_foreach(it, &MyProc->myProcLocks[i])
				{
					const PROCLOCK *lk = dlist_container(PROCLOCK, procLink, it.cur);
					const LOCKTAG *tg = &lk->tag.myLock->tag;
					if (lk->holdMask && tg->locktag_type == LOCKTAG_ADVISORY && (tg->locktag_field4 == SIFT_PART_CHANGE || (tg->locktag_field4 == SIFT_PART_FLUSH && (lk->holdMask & LOCKBIT_ON(ExclusiveLock)))))
						return 1;
				}
			}
			return 0;
		case 124: return i0 == 1 ? (!TransactionIdIsValid(MyProc->xmin) || (MyProc->statusFlags & PROC_XMIN_FLAGS) != 0) : (memcpy((void *) p1, &((Relation) p0)->rd_lockInfo.lockRelId, sizeof(LockRelId)), (uint64) 0);
		case 134:
			if (i0 == 99)
			{
				TransactionId oldest = InvalidTransactionId;
#ifdef SIFT_TESTING
				if (sift_test_cut_with_standby)
					return U64FromFullTransactionId(InvalidFullTransactionId);
#endif
				if (ReplicationSlotCtl != NULL && max_replication_slots > 0)
				{
					ReplicationSlot *slots = (ReplicationSlot *) ((char *) ReplicationSlotCtl + offsetof(ReplicationSlotCtlData, replication_slots));
					LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
					for (int i = 0; i < max_replication_slots; i++)
					{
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
					for (int i = 0; i < max_wal_senders; i++)
					{
						WalSnd *w = &WalSndCtl->walsnds[i];
						pid_t pid;
						XLogRecPtr ap, rc;
						SpinLockAcquire(&w->mutex);
						pid = sift_standby_sender_active(w) ? w->pid : 0;
						ap = w->apply;
						rc = Max(w->write, w->flush);
						SpinLockRelease(&w->mutex);
						if (pid == 0 || (XLogRecPtrIsInvalid(ap) && !XLogRecPtrIsInvalid(rc)))
							continue;
						LWLockAcquire(ProcArrayLock, LW_SHARED);
						{
							PGPROC *pr = BackendPidGetProcWithLock(pid);
							if (pr != NULL && TransactionIdIsValid(pr->xmin) && (!TransactionIdIsValid(oldest) || TransactionIdPrecedes(pr->xmin, oldest)))
								oldest = pr->xmin;
						}
						LWLockRelease(ProcArrayLock);
					}
				return TransactionIdIsValid(oldest) ? U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), oldest)) : U64FromFullTransactionId(InvalidFullTransactionId);
			}
			{
				static const void *const ptrs[] = {
					NULL, NULL, &sift_r3_before_hooks, &sift_r3_sift_hooks, r3_cache_check, r3_session_build_check,
					r3_entry_planner, r3_entry_rel_paths, r3_entry_join_paths, r3_entry_upper_paths, r3_entry_run,
					NULL,
#ifdef SIFT_TESTING
					r3_test_planner, r3_census_run, r3_census_util
#endif
				};
				return i0 == 0 ? (uint64) (uintptr_t) ReplicationSlotControlLock : i0 == 1 ? (uint64) (uintptr_t) ProcArrayLock : i0 < (int64) lengthof(ptrs) ? (uint64) (uintptr_t) ptrs[i0] : (uint64) sift_standby_sender_active((const WalSnd *) p0);
			}
		case 147: return i0 == 0 ? (CritSectionCount == 0 && IsTransactionState()
#if PG_VERSION_NUM >= 180000
			&& (pgaio_my_backend == NULL || pgaio_my_backend->handed_out_io == NULL)
#endif
			) : i0 == 1 ? (SIFT_DIR_TEST_UNLOCKED(), (uint64) 0) : ((((void **) p1)[0] = &((SiftParBarrier *) p0)->joined), (((void **) p1)[1] = &((SiftParBarrier *) p0)->aborted), (uint64) 0);
		case 149:
			if (i0 == 2)
				errcontext("sift maintenance worker of index \"%s\"", (const char *) p0);
			else if (i0)
				errcontext("sift %s \"%s\", segment %llu", ((const char **) p0)[0], ((const char **) p0)[1], (unsigned long long) *(const uint64 *) p1);
			else
				errcontext("sift %s \"%s\"", ((const char **) p0)[0], ((const char **) p0)[1]);
			return 0;
		default: return 0;
	}
}
