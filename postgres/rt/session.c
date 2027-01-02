#include "postgres/ffi.h"
#include "core/pg.h"
#include "optimizer/pathnode.h"
#include "utils/timestamp.h"
#include "access/nbtxlog.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_control.h"
#include "catalog/pg_depend.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "postmaster/interrupt.h"
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "agg/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "storage/proc.h"
#include "access/xlogutils.h"
#include "catalog/pg_proc.h"
#include "commands/defrem.h"
#include "agg/two/ffi.h"
#include "agg/par/ffi.h"
#include "bm25/ffi.h"
#include "col/f2/tier/ffi.h"
#include "col/ffi.h"
#include "table/f1/ffi.h"
#ifdef SIFT_TESTING
#include "col/f1/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/ffi.h"
#include "table/f2/ffi.h"
#endif
#include "core/bounds_eval.h"
#include "postgres/callbacks/rt.h"
#define CACHE_BLOCK_MAX (64 * 1024)
#define PROGRESS_SLOTS 256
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
#define sift_crt_dispatch_rel_is_plain ((bool (*)(Oid)) sift_vtbl_runtime_host_pg[13])
#define sift_crt_start_worker ((SiftWorkerMain (*)(const void *)) sift_vtbl_runtime_host_pg[16])
#define sift_crt_worker_connected ((void (*)(const char *, const char *)) sift_vtbl_runtime_host_pg[19])
#define sift_crt_census_stmt_begin ((void (*)(void)) sift_vtbl_runtime_host_pg[11])
#define sift_crt_census_stmt_abort ((void (*)(void)) sift_vtbl_runtime_host_pg[10])
#define sift_crt_census_stmt_end ((void (*)(const char *)) sift_vtbl_runtime_host_pg[12])
#define sift_crt_rescan_relation ((SiftStatus (*)(Oid, bool *, SiftErrBuf *)) sift_vtbl_runtime_host_pg[15])
#define sift_crt_status_candidate ((SiftStatus (*)(void *, void *, bool *, SiftErrBuf *)) sift_vtbl_runtime_host_pg[17])
#define sift_crt_reads_apply_meta ((bool (*)(SiftMetaReads *, const void *, int, SiftMetaReads *)) sift_vtbl_runtime_host_pg[14])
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
CRT_QUERY(MemoryContext sift_shm_create_context(const char *name), return AllocSetContextCreateInternal(sift_pg_backend_context(), name, ALLOCSET_SMALL_SIZES);)
#endif
ErrorData * sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags) {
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
void sift_subxact_warn_free(ErrorData *e, const char *fmt, ...) {
	va_list		args;
	char		msg[256];
	(void) sift_damage_caught(e);
	va_start(args, fmt);
	vsnprintf(msg, sizeof(msg), fmt, args);
	va_end(args);
	ereport(WARNING, (errmsg("%s", msg), errdetail("%s: %s%s%s", unpack_sql_state(e->sqlerrcode), e->message, e->detail != NULL ? ": " : "", e->detail != NULL ? e->detail : "")));
	FreeErrorData(e);
}
CRT_READ(bool sift_crt_pg_cache_check(int *nv pg_attribute_unused(), void **ex, GucSource src))
	bool *p = guc_malloc(LOG, sizeof(bool));
	if (p == NULL)
		return false;
	*p = (src != PGC_S_DEFAULT);
	*ex = p;
	return true;
}
CRT_READ(bool sift_crt_pg_session_check(char **nv pg_attribute_unused(), void **ex pg_attribute_unused(), GucSource src))
	return (src == PGC_S_DEFAULT || src == PGC_S_OVERRIDE) ? true : (GUC_check_errdetail("pg_sift sets it to the build the session loaded."), false);
}
#ifdef SIFT_TESTING
#define R3_CENSUS_WRAP(fn, sig, prev, std, ca, qexpr) static void fn sig { PG_TRY(); { sift_crt_census_stmt_begin(); if (prev) prev ca; else std ca; } PG_CATCH(); { sift_crt_census_stmt_abort(); PG_RE_THROW(); } PG_END_TRY(); sift_crt_census_stmt_end(qexpr); }
R3_CENSUS_WRAP(crt_census_run, (SIFT_RUN_PARAMS), sift_r3_census_prev_run, standard_ExecutorRun, (SIFT_RUN_ARGS), qd->sourceText)
R3_CENSUS_WRAP(crt_census_util,
			   (PlannedStmt * ps, const char *q, bool ro, ProcessUtilityContext ctx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc),
			   sift_r3_census_prev_util, standard_ProcessUtility, (ps, q, ro, ctx, p, e, d, qc), q)
#endif
static bool crt_plain_walker(Node *n, void *ctx) {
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
	if (IsA(n, RowCompareExpr)) {
		const List *operators = ((const RowCompareExpr *) n)->opnos;
		SIFT_LINEAR_WALK(walk, list_length(operators));
		foreach_oid(opno, operators) {
			SIFT_WALK_STEP(walk);
			if (opno >= FirstNormalObjectId)
				return true;
		}
	}
	if (IsA(n, RangeTblEntry))
		return ((const RangeTblEntry *) n)->rtekind == RTE_RELATION && (!sift_crt_dispatch_rel_is_plain(((const RangeTblEntry *) n)->relid) || ((const RangeTblEntry *) n)->tablesample != NULL || ((const RangeTblEntry *) n)->securityQuals != NIL);
	return IsA(n, Query) ? query_tree_walker((Query *) n, crt_plain_walker, ctx, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES) : expression_tree_walker(n, crt_plain_walker, ctx);
}
static PlannedStmt * crt_entry_planner(SIFT_PLANNER_PARAMS) {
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
static PlannedStmt * crt_test_planner(SIFT_PLANNER_PARAMS) {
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
static void crt_entry_run(SIFT_RUN_PARAMS) {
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
PGDLLEXPORT void sift_worker_main(Datum main_arg) {
	SiftWorkerMain fn = sift_crt_start_worker(MyBgworkerEntry->bgw_extra);
	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	BackgroundWorkerInitializeConnectionByOid(*(const Oid *) MyBgworkerEntry->bgw_extra, InvalidOid, 0);
	sift_crt_worker_connected(MyBgworkerEntry->bgw_type, MyBgworkerEntry->bgw_name);
	SIFT_INVARIANT(fn != NULL, "sift: no main for worker");
	fn(main_arg);
}
typedef struct SiftWorkerSuccess {
	TimestampTz at;
	uint32		ms;
	uint16		job;
} SiftWorkerSuccess;
static bool stamp_worker_success(SiftMetaPageData *meta, void *arg) {
	const SiftWorkerSuccess *note = arg;
	meta->maint_ok_at = note->at;
	meta->maint_ok_ms = note->ms;
	meta->maint_ok_job = note->job;
	return true;
}
CRT_BEGIN(SiftStatus sift_crt_pg_worker_ok(Relation index, int32 job, int64 start, SiftErrBuf *err))
	TimestampTz now = GetCurrentTimestamp();
	SiftWorkerSuccess note = {now, (uint32) Min((now - start) / 1000, PG_UINT32_MAX), job};
	sift_meta_update(index, stamp_worker_success, &note);
CRT_END
static bool crt_fl_visit(BlockNumber blk, const SiftFreeListData *fl, void *arg) {
	return ((bool (*)(BlockNumber, const SiftFreeExtent *, uint32, void *)) ((void **) arg)[0])(blk, fl->ext, fl->n, ((void **) arg)[1]);
}
typedef struct {
	void *target, *arg;
	bool result;
} CrtSubtransaction;
static void rescan_warn(ErrorData *e, Oid oid) { sift_subxact_warn_free(e, "sift maintenance rescan skipped %s after read failure", sift_rel_label(oid)); }
static void rescan_relation(void *arg) {
    CrtSubtransaction *ctx = arg;
    SiftErrBuf err = {0};
    SiftStatus status = sift_crt_rescan_relation(*(Oid *) ctx->target, &ctx->result, &err);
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
typedef struct {
	const void *items;
	int count;
	SiftMetaReads *scans;
} CrtReads;
static bool apply_reads(SiftMetaPageData *m, void *arg) {
    CrtReads *s = arg;
    return sift_crt_reads_apply_meta(m->reads, s->items, s->count, s->scans);
}
CRT_BEGIN(SiftStatus sift_crt_pg_create_slab(uint64 u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	MemoryContextCounters st = {0};
	MemoryContext cx = SlabContextCreate(sift_pg_backend_context(), "SiftCacheBudgetTrack", 2048, u0);
	MemoryContextMemConsumed(cx, &st);
	*out_u1 = st.totalspace - MemoryContextMemAllocated(cx, false);
	*out_ret = (uint64) (uintptr_t) cx;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_progress_open(uint64 u0, SiftPhaseInputs *inputs, uint64 *out_ret, SiftErrBuf *err),
           *inputs = sift_phase_inputs();
           inputs->budget = sift_bound_value(8192);
           inputs->shared = inputs->active = inputs->leader = sift_bound_value(0);
           inputs->consumers = sift_bound_value(1);
           *out_ret = (uint64) (uintptr_t) relation_open(sift_rel_must_exist((Oid) u0), AccessShareLock);)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_uint(uint64 u0, uint64 *out_ret, SiftErrBuf *err),
		   *out_ret = (uint64) ((u0 <= PG_INT64_MAX
									 ? NumericGetDatum(int64_to_numeric(u0))
									 : DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, u0)),
														   ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))));)
CRT_ACTION(SiftStatus sift_crt_pg_text_csv(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall2Coll(text_to_array, C_COLLATION_OID, CStringGetTextDatum(p0), CStringGetTextDatum(",")));)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_sub(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall2(numeric_sub, (Datum) u0, (Datum) u1));)
CRT_ACTION(SiftStatus sift_crt_pg_numeric_in(const char *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (DirectFunctionCall3(numeric_in, CStringGetDatum(p0), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)));)
CRT_BEGIN(SiftStatus sift_crt_pg_phase_total(Relation p0, const char *p1, SiftBoundValue *p2, SiftErrBuf *err))
	const SiftInspectOps *ops = sift_meta_inspect_ops(sift_meta_peek_format(p0), false);
	*p2 = ops ? sift_bound_value(ops->progress_total(p0, strcmp(p1, "promote") == 0)) : sift_bound_unknown();
CRT_END CRT_BEGIN(SiftStatus sift_crt_pg_test_wait(int64 i1, SiftErrBuf *err))
#ifdef SIFT_TESTING
	sift_test_wait((int) i1);
#endif
CRT_END CRT_BEGIN(SiftStatus sift_crt_pg_gate_verify(SiftErrBuf *err))
#ifdef SIFT_TESTING
	SIFT_TEST_GATE(sift_test_check_gate, 19);
#endif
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
CRT_END SiftStatus sift_crt_pg_read_page(Relation index, void *dst, BlockNumber block, uint64 gen, int type, uint32 *used, SiftErrBuf *err) {
	CRT_TRY
		Buffer buf = read_share_locked(index, block);
		Page page = BufferGetPage(buf);
		sift_store_check_page(index, buf, (SiftPageType) type, gen);
		*used = SiftPageGetUsed(page);
		if (*used > 0 && dst != NULL)
			memcpy(dst, SiftPageGetData(page), Min(*used, SIFT_PAGE_PAYLOAD));
		UnlockReleaseBuffer(buf);
	CRT_FINISH
}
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
SiftStatus sift_crt_pg_read_view(Relation p0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY bool lk = true;
		SIFT_TEST_MUTANT(4, lk = false);
		if (lk)
			LockPage(p0, SIFT_MAINT_LOCK_BLKNO, ShareLock);
*out_ret = (uint64) (uintptr_t) sift_dir_read(p0); CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_maint_step(Relation p0, const SiftMaintClaim *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) sift_f2_maint_step(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_rescan(Relation p0, SiftErrBuf *err), sift_f2_rescan_rel(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_request(Relation p0, SiftErrBuf *err), sift_derived_request(p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_rescan_one(Oid oid, SiftErrBuf *err))
	CrtSubtransaction ctx = {&oid, NULL, false};
	ErrorData *e = sift_run_in_subxact(rescan_relation, &ctx, NULL, NULL, 0);
	if (e) {
		sift_subxact_warn_free(e, "sift maintenance rescan skipped %s after read failure", sift_rel_label(oid));
		if (ctx.result)
			(void) sift_maint_enqueue_here(&(SiftMaintReq){.db = MyDatabaseId, .rel = oid, .kind = SIFT_MK_DERIVED_REFRESH, .tier = SIFT_MAINT_TIER_DEFAULT});
	}
CRT_END CRT_ACTION(SiftStatus sift_crt_pg_derived_wants_restart(Relation index, bool *restart, SiftErrBuf *err), *restart = sift_derived_wants_restart(index);)
CRT_BEGIN(SiftStatus sift_crt_pg_restart_derived(Relation index, bool *restart, SiftErrBuf *err))
	CrtSubtransaction st = {index, NULL, false};
	ErrorData *e = sift_run_in_subxact(check_restart, &st, NULL, NULL, 0);
	*restart = e != NULL || st.result;
	if (e)
		rescan_warn(e, RelationGetRelid(index));
CRT_END CRT_BEGIN(SiftStatus sift_crt_pg_run_step(SiftCheckStep step, void *arg, MemoryContext cx, ErrorData **error, int *code, SiftErrBuf *err))
	*error = sift_run_in_subxact(step, arg, NULL, cx, 0);
	*code = *error ? (*error)->sqlerrcode : 0;
CRT_END CRT_BEGIN(SiftStatus sift_crt_pg_status_row(void *candidate, void *row, MemoryContext cx, bool rollback, ErrorData **error, uint64 *result, SiftErrBuf *err))
	CrtSubtransaction st = {candidate, row, false};
	*error = sift_run_in_subxact(status_candidate, &st, cx, CurrentMemoryContext, rollback ? SIFT_SUBXACT_ROLLBACK : 0);
	*result = st.result;
CRT_END CRT_ACTION(SiftStatus sift_crt_pg_extent_add(SiftExtentList *p0, uint64 u0, SiftErrBuf *err), sift_extlist_add(p0, (BlockNumber) u0);)
SiftStatus sift_crt_pg_page_data(Relation index, uint64 gen, bool lock, Buffer buf, size_t end, const void **data, SiftErrBuf *err) {
	bool volatile locked = false;
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		if (lock)
			LockBuffer(buf, BUFFER_LOCK_SHARE), locked = true;
		sift_store_check_page(index, buf, SIFT_PT_DATA, gen);
		if (end > SiftPageGetUsed(BufferGetPage(buf)))
			SIFT_CORRUPT(index, "Read past the %u written bytes of block %u (segment %llu).", SiftPageGetUsed(BufferGetPage(buf)), BufferGetBlockNumber(buf), (unsigned long long) gen);
		*data = SiftPageGetData(BufferGetPage(buf));
	} SIFT_HOST_CATCH();
	if (status != SIFT_STATUS_OK && locked) {
		if (!BufferIsLocal(buf))
			HOLD_INTERRUPTS();
		LockBuffer(buf, BUFFER_LOCK_UNLOCK);
	}
	return status;
}
CRT_BEGIN(SiftStatus sift_crt_pg_wait_latch(uint64 u0, int64 i0, SiftErrBuf *err))
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (long) i0, (uint32) u0);
	ResetLatch(MyLatch);
	CHECK_FOR_INTERRUPTS();
CRT_END
SiftStatus sift_crt_pg_log_reuse(void *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY Relation idx = p0;
		FullTransactionId h = FullTransactionIdFromU64(u1);
		xl_btree_reuse_page r = {.locator = idx->rd_locator, .block = (BlockNumber) u0, .snapshotConflictHorizon = h};
		if (!sift_standby_conflicts || !FullTransactionIdIsValid(h) || !XLogStandbyInfoActive() || !RelationNeedsWAL(idx)) {
			*out_ret = 0;
			goto done;
		}
		XLogBeginInsert();
		XLogRegisterData((char *) &r, SizeOfBtreeReusePage);
		XLogInsert(RM_BTREE_ID, XLOG_BTREE_REUSE_PAGE);
		*out_ret = 1;
done: ;  CRT_FINISH
}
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
CRT_ACTION(SiftStatus sift_crt_pg_rethrow(ErrorData *p0, SiftErrBuf *err), sift_error_rethrow(p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_update_reads(Relation p0, void *p1, void *p2, int64 i0, SiftErrBuf *err))
	CrtReads st = {p1, (int) i0, p2};
	sift_meta_update(p0, apply_reads, &st);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_check_derived(SiftCheck *p0, uint64 u0, SiftErrBuf *err), sift_derived_check(p0, (Oid) u0);)
CRT_BEGIN(SiftStatus sift_crt_pg_register_worker(const char *p0, const char *p1, void *p2, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
BackgroundWorker bw = {.bgw_flags =
						   BGWORKER_SHMEM_ACCESS | BGWORKER_BACKEND_DATABASE_CONNECTION | SIFT_BGW_INTERRUPTIBLE,
					   .bgw_start_time = BgWorkerStart_RecoveryFinished,
					   .bgw_restart_time = BGW_NEVER_RESTART,
					   .bgw_library_name = "pg_sift",
					   .bgw_function_name = "sift_worker_main",
					   .bgw_main_arg = (Datum) u0};
BackgroundWorkerHandle *h;
snprintf(bw.bgw_name, BGW_MAXLEN, "sift %s %s", p0, p1);
snprintf(bw.bgw_type, BGW_MAXLEN, "sift %s", p0);
if (u1 > 0 && p2 != NULL)
	memcpy(bw.bgw_extra, p2, Min((size_t) u1, (size_t) BGW_EXTRALEN));
sift_bgw_stamp_build(&bw);
*out_ret = RegisterDynamicBackgroundWorker(&bw, &h);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_index_options(void *p0, void *p2, void **out_p1, void **out_p2, uint64 *out_u0, uint64 *out_ret, SiftErrBuf *err))
	Relation idx = p0;
	*out_ret = (*out_p1 = p2 ? (void *) idx->rd_indam->amoptions(PointerGetDatum(p2), false) : NULL, *out_p2 = idx->rd_options, *out_u0 = idx->rd_rel->relam, (uint64) sift_maint_options(idx)->enabled);
CRT_END
CRT_QUERY(uint64 sift_crt_pg_track_lookup(void), return (SIFT_STEP(TRACKED_CONTEXT_LOOKUP), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_notices(void), return (sift_progress_notices && message_level_is_interesting(NOTICE));)
CRT_QUERY(bool sift_crt_pg_ctype_c(Oid collid), return sift_ctype_is_c(collid);)
CRT_QUERY(bool sift_crt_pg_deterministic(Oid collid), return (GetDatabaseEncoding() == PG_UTF8 && (pg_newlocale_from_collation(collid))->deterministic);)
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
CRT_READ(uint64 sift_crt_pg_release_view(Relation index, SiftDirSnapshot *snap))
	sift_dir_free(snap);
	SIFT_TEST_MUTANT(4, return 0);
	UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, ShareLock);
	return 0;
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
CRT_READ(uint64 sift_crt_pg_explain_state(ExplainState *p0))
#if PG_VERSION_NUM >= 180000
	return (GetExplainExtensionState(p0, sift_r3_explain_ext_id) != NULL);
#else
	return 0;
#endif
}
CRT_QUERY(uint64 sift_crt_pg_planner(void), return (uint64) (uintptr_t) crt_entry_planner;)
CRT_QUERY(uint64 sift_crt_pg_rel_paths(void), return (uint64) (uintptr_t) crt_entry_rel_paths;)
CRT_QUERY(uint64 sift_crt_pg_join_paths(void), return (uint64) (uintptr_t) crt_entry_join_paths;)
CRT_QUERY(uint64 sift_crt_pg_upper_paths(void), return (uint64) (uintptr_t) crt_entry_upper_paths;)
CRT_QUERY(uint64 sift_crt_pg_executor_run(void), return (uint64) (uintptr_t) crt_entry_run;)
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_test_plan(void), return (uint64) (uintptr_t) crt_test_planner;)
CRT_QUERY(uint64 sift_crt_pg_census_run(void), return (uint64) (uintptr_t) crt_census_run;)
CRT_QUERY(uint64 sift_crt_pg_census_util(void), return (uint64) (uintptr_t) crt_census_util;)
#endif
typedef struct R3EpochHold {
	MemoryContextCallback cb;
	RelFileLocator loc;
} R3EpochHold;
/* ---- Globals ---- */
int			sift_shared_cache_kb = 0;
int			sift_max_server_memory_usage = 0;
SiftStructEpochStats sift_struct_epoch_stats;
#ifdef SIFT_TESTING
R3_G(bool sift_enable_shared_cache_val, false);
uint64_t	sift_steps[SIFT_STEP_COUNT];
const int64_t sift_limit_default[SIFT_LIM_COUNT] = {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) [SIFT_LIM_##id] = (value),
	SIFT_LIMITS(X)
#undef X
};
typedef struct R3LimitRow {
	const char *id, *macro;
	bool		hooked;
} R3LimitRow;
static const R3LimitRow crt_limit_rows[SIFT_LIM_COUNT] = {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) [SIFT_LIM_##id] = {#id, macro, (hooked) != 0},
	SIFT_LIMITS(X)
#undef X
};
int64_t		sift_limit_eff[SIFT_LIM_COUNT] = {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) [SIFT_LIM_##id] = (value),
	SIFT_LIMITS(X)
#undef X
};
R3_G0(char *sift_r3_test_limits_val);
#endif
#define sift_crt_struct_epoch_release_hold ((void (*)(const RelFileLocator *)) sift_vtbl_runtime_host_pg[18])
#define sift_crt_limits_parse ((bool (*)(const char *, const void *, const int64 *, size_t, int64 *, char *, size_t, char *, size_t)) sift_vtbl_runtime_host_pg_testing[1])
/* ---- Preserved SHM/DSA/FC/Quota cross-module C leaves ---- */
CRT_QUERY(void sift_shm_host_spin_lock(void *l), SpinLockAcquire((slock_t *) l);)
CRT_QUERY(void sift_shm_host_spin_unlock(void *l), SpinLockRelease((slock_t *) l);)
CRT_QUERY(void sift_shm_host_backoff_no_cfi(uint32 *s), sift_spin_backoff_no_cfi(s);)
#if PG_VERSION_NUM >= 180000
int			sift_r3_explain_ext_id;
static const char sift_r3_explain_opt_on;
static explain_per_plan_hook_type crt_prev_per_plan;
static explain_per_node_hook_type crt_prev_per_node;
static void (*crt_rs_per_plan)(void *es);
static void (*crt_rs_per_node)(void *ps, void *es);
static void
crt_opt_sift(ExplainState *es, DefElem *opt, ParseState *ps pg_attribute_unused()) {
	if (defGetBoolean(opt)) {
		SetExplainExtensionState(es, sift_r3_explain_ext_id, (void *) &sift_r3_explain_opt_on);
		agg_explain_begin();
	}
}
static void
crt_per_plan_hook(PlannedStmt *ps, IntoClause *into, ExplainState *es,
				 const char *qstr, ParamListInfo params, QueryEnvironment *qenv)
{
	if (crt_prev_per_plan)
		crt_prev_per_plan(ps, into, es, qstr, params, qenv);
	if (crt_rs_per_plan)
		crt_rs_per_plan(es);
}
static void
crt_per_node_hook(PlanState *ps, List *anc, const char *rel, const char *pname, ExplainState *es)
{
	if (crt_prev_per_node)
		crt_prev_per_node(ps, anc, rel, pname, es);
	if (crt_rs_per_node)
		crt_rs_per_node(ps, es);
}
#endif
void
sift_r3_pg_explain_init(void (*per_plan)(void *), void (*per_node)(void *, void *)) {
#if PG_VERSION_NUM >= 180000
	sift_r3_explain_ext_id = GetExplainExtensionId("pg_sift");
#if PG_VERSION_NUM >= 190000
	RegisterExtensionExplainOption("sift", crt_opt_sift, GUCCheckBooleanExplainOption);
#else
	RegisterExtensionExplainOption("sift", crt_opt_sift);
#endif
	crt_rs_per_plan = per_plan;
	crt_rs_per_node = per_node;
	crt_prev_per_plan = explain_per_plan_hook;
	explain_per_plan_hook = crt_per_plan_hook;
	crt_prev_per_node = explain_per_node_hook;
	explain_per_node_hook = crt_per_node_hook;
#else
	(void) per_plan;
	(void) per_node;
#endif
}
/* ---- Exit/GUC callbacks ---- */
#ifdef SIFT_TESTING
CRT_READ(bool sift_crt_pg_limits_check(char **nv, void **ex, GucSource src pg_attribute_unused()))
	int64 *ov = guc_malloc(LOG, sizeof(int64) * SIFT_LIM_COUNT);
	char em[256] = {0}, eh[256] = {0};
	if (ov == NULL)
		return false;
	if (!sift_crt_limits_parse(*nv, crt_limit_rows, sift_limit_default, SIFT_LIM_COUNT, ov, em, sizeof(em), eh, sizeof(eh))) {
		GUC_check_errmsg("%s", em);
		if (eh[0])
			GUC_check_errhint("%s", eh);
		guc_free(ov);
		return false;
	}
	*ex = ov;
	return true;
}
#endif
/* ---- Retired 6.0 weak SQL shims ---- */
static _Noreturn void
crt_ret_err(const char *s, const char *r) {
	if (r != NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("%s cannot run before ALTER EXTENSION pg_sift UPDATE TO '6.0'", s), errhint("Run ALTER EXTENSION pg_sift UPDATE TO '6.0'; in this database; %s keeps working after it, and %s is its successor.", s, r)));
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("%s was removed in pg_sift 6.0", s), errhint("See the pg_sift 6.0 upgrade notes for its replacement.")));
}
#define R3_DEF(c, s, r) extern PGDLLEXPORT const Pg_finfo_record *pg_finfo_##c(void); __attribute__((weak)) const Pg_finfo_record *pg_finfo_##c(void) { static const Pg_finfo_record f = {1}; return &f; } extern PGDLLEXPORT Datum c(PG_FUNCTION_ARGS); __attribute__((weak)) Datum c(PG_FUNCTION_ARGS) { crt_ret_err(s, r); }
#define R3_RET(c, s, r) R3_DEF(c, s, r)
#define R3_REM(c, s) R3_DEF(c, s, NULL)
R3_RET(sift_col_index_advice, "sift.index_advice", "sift.index_choices()")
R3_RET(sift_col_key_cut_decision, "sift.key_cut_decision", "sift.index_choices()")
R3_RET(sift_col_arena_status, "sift.col_arena_status", "sift.status()")
R3_RET(sift_col_stamps, "sift.col_stamps", "sift.parts()")
R3_RET(sift_col_track_convert, "sift.col_track_convert", "nothing: it has no work left")
R3_RET(sift_col_tracking, "sift.col_tracking", "sift.status()")
R3_RET(sift_col_unit_aggs_sql, "sift.col_unit_agg", "sift.col_granules()")
R3_RET(sift_col_unit_hists_sql, "sift.col_unit_hist", "sift.col_granules()")
R3_RET(sift_col_rollup_counters, "sift.col_rollup_counters", "sift.activity()")
R3_RET(sift_col_rollup_queue, "sift.col_rollup_queue", "sift.activity()")
R3_RET(sift_col_rollup_refresh, "sift.col_rollup_refresh", "sift.maintain()")
R3_RET(sift_col_rollup_misses, "sift.col_rollup_misses", "sift.explain_why()")
R3_RET(sift_col_shrink_history, "sift.col_shrink_history", "sift.space()")
R3_RET(sift_col_verify, "sift.col_verify", "sift.check()")
R3_RET(sift_table_verify, "sift.table_verify", "sift.check()")
R3_RET(sift_col_promote, "sift.col_promote", "sift.promote()")
R3_RET(sift_col_merge, "sift.col_merge", "sift.merge()")
R3_RET(sift_col_maintain, "sift.col_maintain", "sift.maintain()")
R3_RET(sift_table_maintain, "sift.table_maintain", "sift.maintain()")
R3_RET(sift_index_info, "sift.index_info", "sift.space()")
R3_RET(sift_col_index_info, "sift.col_index_info", "sift.space()")
R3_RET(sift_col_space, "sift.col_space", "sift.space()")
R3_RET(sift_table_space, "sift.table_space", "sift.space()")
R3_RET(sift_col_segments, "sift.col_segments", "sift.parts()")
R3_RET(sift_table_segments, "sift.table_segments", "sift.parts()")
R3_RET(sift_agg_refusal_actions, "sift.refusal_actions", "sift.refusal_slugs()")
R3_RET(sift_stats, "sift.stats", "sift.stats(true)")
R3_RET(sift_col_value_store_usage, "sift.col_value_store_usage", "sift.status()")
R3_RET(sift_col_value_store_members, "sift.col_value_store_members", "sift.status()")
R3_REM(sift_col_track_old_rows, "sift.col_track_old_rows")
R3_REM(sift_col_value_store_begin, "sift._col_value_store_begin")
R3_REM(sift_col_value_store_end, "sift._col_value_store_end")
R3_REM(sift_create_projection, "sift.create_projection")
R3_REM(sift_drop_projection, "sift.drop_projection")
R3_REM(sift_projection_list, "sift.projection_list")
static Node *
crt_jb_swap(Node *n, void *ctx) {
	if (!n)
		return NULL;
	SIFT_SKIP_CONST_LIST(n, n);
	n = IsA(n, Query) ? (Node *) query_tree_mutator((Query *) n, crt_jb_swap, ctx, QTW_DONT_COPY_QUERY) : expression_tree_mutator(n, crt_jb_swap, ctx);
	if (IsA(n, FuncExpr) && ((FuncExpr *) n)->funcid == F_JSON_BUILD_OBJECT_ANY)
		((FuncExpr *) n)->funcid = *(Oid *) ctx;
	return n;
}
static bool
crt_jb_calls(Node *n, void *ctx) {
	if (!n)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Query) ? query_tree_walker((Query *) n, crt_jb_calls, ctx, 0) : ((IsA(n, FuncExpr) && ((FuncExpr *) n)->funcid == F_JSON_BUILD_OBJECT_ANY) || expression_tree_walker(n, crt_jb_calls, ctx));
}
#define R3_CB(sig, body) static void sig { body; }
R3_CB(crt_epoch_hold_cb(void *arg), sift_crt_struct_epoch_release_hold(&((R3EpochHold *) arg)->loc))
typedef struct SiftCrtDsaAttachReq {
	SiftShmDsa *shared;
	int			tranche;
	dsa_area  **local;
	MemoryContext *cx;
	bool	   *registered;
	bool		create;
	bool		keep;
	const char *ctx_name;
	const char *test_name;
	pg_on_exit_callback leave;
	Datum		arg;
} SiftCrtDsaAttachReq;
CRT_BEGIN(SiftStatus sift_crt_pg_check_trigger(void *p0, const char *p1, uint64 *out_ret, SiftErrBuf *err))
	FunctionCallInfo fc = p0;
	TriggerData *td = (TriggerData *) fc->context;
	if (!CALLED_AS_TRIGGER(fc) || !TRIGGER_FIRED_BEFORE(td->tg_event) || !TRIGGER_FIRED_FOR_ROW(td->tg_event)) {
		*out_ret = 1;
		goto done;
	}
	*out_ret = RelationGetNamespace(td->tg_relation) != get_namespace_oid("sift", false) || strcmp(RelationGetRelationName(td->tg_relation), strchr(p1, '.') + 1) != 0 ? 2 : 0;
done: ; CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_json_calls(Node *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (OidIsValid(sift_catalog()->json_build_object_func) && crt_jb_calls(p0, NULL));)
CRT_BEGIN(SiftStatus sift_crt_pg_json_swap(Query *p0, SiftErrBuf *err))
	Oid sw = sift_catalog()->json_build_object_func;
	if (OidIsValid(sw) && object_aclcheck(ProcedureRelationId, sw, GetUserId(), ACL_EXECUTE) == ACLCHECK_OK)
		query_tree_mutator(p0, crt_jb_swap, &sw, QTW_DONT_COPY_QUERY);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_tbm_begin(TIDBitmap *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) sift_tbm_begin(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_tbm_next(SiftTbmIter *p0, BlockNumber *p1, bool *p2, OffsetNumber *p3, int *p4, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_tbm_next(p0, p1, p2, p3, p4);)
CRT_ACTION(SiftStatus sift_crt_pg_tbm_end(SiftTbmIter *p0, SiftErrBuf *err), sift_tbm_end(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_filter_build(const char *p0, SiftErrBuf *err), SIFT_DAMAGE_DATA(NULL, errmsg("%s", p0));)
SiftStatus sift_crt_pg_record_reuse(Relation p0, void *p1, uint64 u0, SiftErrBuf *err)
{
	CRT_TRY Relation	rel = p0;
		if (sift_vm_rmgr_active() && RelationNeedsWAL(rel) && XLogStandbyInfoActive()) {
			XLogBeginInsert();
			XLogRegisterData((char *) p1, u0);
			XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_STRUCT_REUSE);
	}  CRT_FINISH
}
CRT_READ(SiftStatus sift_crt_pg_reuse_data(XLogReaderState *p0, void **out_p1, uint64 *out_u0, uint64 *out_ret, SiftErrBuf *err)) XLogReaderState *r = p0;
	*out_p1 = XLogRecGetData(r);
	*out_u0 = XLogRecGetDataLen(r);
	*out_ret = InHotStandby ? 1 : 0;
	return SIFT_STATUS_OK; }
SiftStatus sift_crt_pg_epoch_hold(Relation p0, MemoryContext p1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY R3EpochHold *h = MemoryContextAlloc(p1, sizeof(R3EpochHold));
		if (!sift_struct_epoch_enter(p0)) {
			pfree(h);
			{
				*out_ret = 0;
				goto done;
			}
		}
		h->loc = p0->rd_locator;
		h->cb = (MemoryContextCallback) {crt_epoch_hold_cb, h, NULL};
		MemoryContextRegisterResetCallback(p1, &h->cb);
		*out_ret = 1;
done: ;  CRT_FINISH
}
SiftStatus sift_crt_pg_limit_defaults(const SiftResource *p0, void *p1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY const SiftPhaseInputs *d = p1;
		ArrayBuildState *vals = initArrayResult(INT8OID, CurrentMemoryContext, false);
		char *ids = pstrdup(p0->limits), *nx;
		sift_phase_visit(sift_resource_id(core_progress_read, limit_defaults_visits, count));
		for (char *id = ids; *id; id = nx) {
			nx = strchr(id, ',');
			nx = nx ? (*nx = '\0', nx + 1) : id + strlen(id);
#define X(name) if (strcmp(id, #name) == 0) accumArrayResult(vals, Int64GetDatum(d->lim_##name.value), false, INT8OID, CurrentMemoryContext);
			SIFT_BOUND_LIMITS(X)
#undef X
		}
		*out_ret = (uint64) makeArrayResult(vals, CurrentMemoryContext); CRT_FINISH
}
CRT_READ(SiftStatus sift_crt_pg_phase_inputs(SiftPhaseInputs *p0, SiftErrBuf *err)) *p0 = sift_phase_inputs();
	return SIFT_STATUS_OK; }
CRT_READ(SiftStatus sift_crt_pg_resource_bound(const SiftPhaseInputs *p0, SiftBoundValue *p1, int64 i1, SiftErrBuf *err)) *p1 = sift_resource_bound((SiftResourceId) i1, p0);
	return SIFT_STATUS_OK; }
SiftStatus sift_crt_pg_reserve_blocks(Relation p0, void *p1, void *p2, SiftErrBuf *err)
{
	CRT_TRY Relation rel = p0;
		SMgrRelation srel = RelationGetSmgr(rel);
		BlockNumber blks[2] = {SIFT_METAPAGE_BLKNO, SIFT_DIRECTORY_BLKNO};
		Page pgs[2] = {p1, p2};
		MyProc->delayChkptFlags |= DELAY_CHKPT_START;
		PG_TRY(); {
			if (RelationNeedsWAL(rel)) {
				log_newpages(&srel->smgr_rlocator.locator, MAIN_FORKNUM, 2, blks, pgs, true);
				XLogFlush(PageGetLSN(pgs[1]));
			}
			for (int i = 0; i < 2; i++) {
				sift_page_set_checksum(pgs[i], blks[i]);
				smgrextend(srel, MAIN_FORKNUM, blks[i], pgs[i], false);
			}
	} PG_FINALLY(); {
			MyProc->delayChkptFlags &= ~DELAY_CHKPT_START;
	} PG_END_TRY(); CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_reserve_below(Relation p0, uint64 u0, uint64 u1, uint64 u2, int64 i1, uint64 *out_u3, uint64 *out_ret, SiftErrBuf *err))
	Buffer mb = lock_meta(p0, SIFT_BUF_LOCK_EXCLUSIVE);
	uint32 got = 0;
	BlockNumber s = i1 ? alloc_blocks_below(p0, mb, (uint32) u0, (uint32) u1, (BlockNumber) u2, &got) : alloc_blocks(p0, mb, (uint32) u0, (uint32) u1, &got);
	UnlockReleaseBuffer(mb);
	*out_u3 = got;
	*out_ret = s;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_store_release(Relation p0, void *p1, int64 i1, SiftErrBuf *err), store_update(p0, &(SiftDirChange) {.release = p1, .nrelease = (int) i1, .extra = InvalidBuffer}, false, NULL);)
CRT_ACTION(SiftStatus sift_crt_pg_new_locked(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) new_locked(p0, (BlockNumber) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_maintain(MaintainResult *p1, uint64 u0, SiftErrBuf *err), sift_derived_maintain((Oid) u0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_base(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_derived_base_oid(p0, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_status(StatusRow *p0, Relation p1, Relation p2, Relation p3, SiftErrBuf *err), sift_derived_status(p0, p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_unapplied(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (sift_tbl_ops_of_major((uint16) u0)->options_unapplied != NULL && sift_tbl_ops_of_major((uint16) u0)->options_unapplied(p0));)
CRT_ACTION(SiftStatus sift_crt_pg_key_fits(uint64 u0, uint64 u1, int64 i1, uint64 *out_ret, SiftErrBuf *err),
		   *out_ret = (sift_col_numeric_key_fits((int) i1, (Datum) u0) &&
					   (!u1 || sift_col_numeric_key((int) i1, (Datum) u0, SIFT_COL_ROUND_DOWN) ==
								   sift_col_numeric_key((int) i1, (Datum) u0, SIFT_COL_ROUND_UP)));)
CRT_READ(uint64 sift_crt_pg_spin_init(slock_t *p0))
	SpinLockInit(p0);
	return 0;
}

CRT_QUERY(uint64 sift_crt_pg_epoch_stats(void), return (uint64) (uintptr_t) &sift_struct_epoch_stats;)
CRT_READ(uint64 sift_crt_pg_attach_dsa(const void *p0))
	const SiftCrtDsaAttachReq *r = p0;
	dsa_area *a = sift_shm_dsa_attach(r->shared, r->tranche, r->local, r->cx, r->registered, r->create && !IsInParallelMode(), r->keep, r->ctx_name, r->test_name, r->leave, r->arg);
	return (uint64) (uintptr_t) a;
}
CRT_QUERY(uint64 sift_crt_pg_shm_wait(void), return (sift_shm_wait(), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_shm_wait_done(void), return (sift_shm_wait_done(), (uint64) 0);)
CRT_QUERY(void sift_crt_pg_backoff(int tries), sift_shm_backoff(tries);)
CRT_QUERY(uint64 sift_crt_pg_schema_column(const SiftStoreSchema *p0, int16 att), return ((att > 0 && att <= p0->natts && p0->att_first[att] >= 0) ? (uint64) (uintptr_t) &p0->leaves->cols[p0->att_first[att]] : 0);)
CRT_QUERY(uint64 sift_crt_pg_opfamily(const SiftStoreSchema *p0, int16 att), return p0->att_opfamily[att];)
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_limit_rows(void), return (uint64) (uintptr_t) &crt_limit_rows;)
#endif
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_defaults(void), return (uint64) (uintptr_t) &sift_limit_default;)
#endif
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_effective(void), return (uint64) (uintptr_t) &sift_limit_eff;)
#endif
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_limit_count(void), return (uint64) SIFT_LIM_COUNT;)
#endif
