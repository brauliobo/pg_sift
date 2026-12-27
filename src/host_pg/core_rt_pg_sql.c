/*
 * host_pg/core_rt_pg_sql.c - Irreducible PG leaf primitives, globals, retired shims,
 * and SQL trampolines (Part 2: SHM, SQL/inspect, jsonbuild, argext, tokenize, store/qual, par/hybrid, bounds/limits).
 */
#include "host_pg/ffi_pg.h"
#include "core/ffi.h"
#include "executor/spi.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/backend_status.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"
#include "access/heapam.h"
#include "access/xlogutils.h"
#include "catalog/namespace.h"
#include "catalog/pg_authid_d.h"
#include "catalog/pg_proc.h"
#include "commands/defrem.h"
#include "commands/progress.h"
#include "nodes/makefuncs.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/json.h"
#include "utils/jsonfuncs.h"
#include "agg/ffi.h"
#include "agg/hybrid/hybrid.h"
#include "agg/planning.h"
#include "agg/topn/ffi.h"
#include "bm25/ffi.h"
#include "bm25/runs.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/int.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/store/int.h"
#include "core/f2/ffi.h"
#include "core/quarantine/ffi.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "table/ffi.h"
#ifdef SIFT_TESTING
#include "agg/filter/ffi.h"
#include "agg/first/ffi.h"
#include "agg/par/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "bm25/eval/int.h"
#include "col/f1/ffi.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/compact/compact.h"
#include "col/f2/ffi.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/proj/proj.h"
#include "col/f2/tier/ffi.h"
#include "col/ffi.h"
#include "col/shred/shred.h"
#include "col/skip/skip.h"
#include "table/f1/ffi.h"
#include "table/f2/col_delta/ffi.h"
#include "table/f2/lock/ffi.h"
#endif
#include "core/bounds_eval.h"
typedef struct SiftArgMeta {
	Oid			cmp_type, val_type, collation;
	int16		cmp_len, val_len;
	bool		cmp_byval, val_byval;
	FmgrInfo	cmp_fn;
} SiftArgMeta;
typedef struct SiftArgState {
	SiftArgMeta *m;
	bool		has, val_null;
	Datum		cmp, val;
} SiftArgState;
typedef struct R3EpochHold {
	MemoryContextCallback cb;
	RelFileLocator loc;
} R3EpochHold;
/* ---- Globals ---- */
int			sift_shared_cache_kb = 0;
int			sift_max_server_memory_usage = 0;
SiftStructEpochStats sift_struct_epoch_stats;
#ifdef SIFT_TESTING
#define R3_G(d, v) extern d; d = v
#define R3_G0(d) extern d; d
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
extern void sift_crt_struct_epoch_release_hold(const RelFileLocator *);
extern bool sift_crt_limits_parse(const char *, const void *, const int64 *, size_t, int64 *, char *, size_t, char *, size_t);
/* ---- Preserved SHM/DSA/FC/Quota cross-module C leaves ---- */
#define CRT_TRY SiftStatus status; SIFT_HOST_TRY(err, status) {
#define CRT_BEGIN(proto) extern proto; proto { CRT_TRY
#define CRT_FINISH } SIFT_HOST_CATCH(); return status;
#define CRT_END CRT_FINISH }
#define CRT_READ(proto) extern proto; proto {
#define CRT_QUERY(proto, ...) extern proto; proto { __VA_ARGS__ }
#define CRT_ACTION(proto, ...) CRT_BEGIN(proto) __VA_ARGS__ CRT_END
CRT_QUERY(void sift_shm_host_lwlock_acq(void *l, bool ex), LWLockAcquire((LWLock *) l, ex ? LW_EXCLUSIVE : LW_SHARED);)
CRT_QUERY(void sift_shm_host_lwlock_rel(void *l), LWLockRelease((LWLock *) l);)
CRT_QUERY(void sift_shm_host_spin_lock(void *l), SpinLockAcquire((slock_t *) l);)
CRT_QUERY(void sift_shm_host_spin_unlock(void *l), SpinLockRelease((slock_t *) l);)
CRT_QUERY(void *sift_shm_host_dsa_addr(void *a, uint64 dp), return dsa_get_address((dsa_area *) a, (dsa_pointer) dp);)
CRT_QUERY(uint64 sift_shm_host_dsa_alloc_nooom(void *a, size_t b), return dsa_allocate_extended((dsa_area *) a, b, DSA_ALLOC_NO_OOM);)
CRT_QUERY(uint64 sift_shm_host_dsa_alloc_zero_nooom(void *a, size_t b), return dsa_allocate_extended((dsa_area *) a, b, DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);)
CRT_QUERY(void sift_shm_host_dsa_free(void *a, uint64 dp), dsa_free((dsa_area *) a, (dsa_pointer) dp);)
CRT_QUERY(void sift_shm_host_backoff_no_cfi(uint32 *s), sift_spin_backoff_no_cfi(s);)
CRT_QUERY(int32 sift_fc_host_my_pid(void), return MyProcPid;)
#if PG_VERSION_NUM >= 180000
extern int	sift_r3_explain_ext_id;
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
static bool
crt_limits_check(char **nv, void **ex, GucSource src pg_attribute_unused()) {
	int64 *ov = guc_malloc(LOG, sizeof(int64) * SIFT_LIM_COUNT);
	char em[256] = {0}, eh[256] = {0};
	if (ov == NULL) return false;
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
/* ---- Part 2 PG_FUNCTION_INFO_V1 SQL trampolines ---- */
#define CRT_SQL_BODY(fn) extern SiftStatus fn##_entry(FunctionCallInfo, Datum *, bool *, SiftErrBuf *); extern PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS); PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { Datum d = 0; bool n = false; SIFT_RS_CALL(NULL, fn##_entry(fcinfo, &d, &n, &_sift_eb)); if (n) PG_RETURN_NULL(); return d; }
#define CRT_SQL(fn) PG_FUNCTION_INFO_V1(fn); CRT_SQL_BODY(fn)
CRT_SQL(sift_may_inspect_sql)
CRT_SQL(sift_may_inspect_outer)
CRT_SQL(sift_require_owner)
CRT_SQL(sift_require_select)
CRT_SQL_BODY(sift_json_build_object)
CRT_SQL(sift_argmax_trans)
CRT_SQL(sift_argmin_trans)
CRT_SQL(sift_argmax_combine)
CRT_SQL(sift_argmin_combine)
CRT_SQL(sift_argext_serial)
CRT_SQL(sift_argext_deserial)
CRT_SQL(sift_argext_final)
CRT_SQL_BODY(sift_tokenize)
CRT_SQL_BODY(sift_index_format)
CRT_SQL(sift_parts)
CRT_SQL(sift_space)
CRT_SQL(sift_maintain)
CRT_SQL(sift_status)
CRT_SQL(sift_status_health)
CRT_SQL(sift_derived_lag)
CRT_SQL(sift_table_options_unapplied)
CRT_SQL(sift_l0_backlog_due)
#ifdef SIFT_TESTING
CRT_SQL(sift_test_f2_epoch_leave)
CRT_SQL(sift_test_f2_epoch_stats)
CRT_SQL(sift_test_par_pool_idle)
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
R3_RET(sift_verify, "sift.verify", "sift.check()")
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
	if (!n) return false;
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
CRT_BEGIN(SiftStatus sift_crt_pg_may_inspect(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
	bool m = false;
	*out_ret = has_privs_of_role((Oid) u0, ROLE_PG_MONITOR) || (OidIsValid((Oid) u1) && pg_class_aclcheck_ext((Oid) u1, (Oid) u0, ACL_SELECT | ACL_MAINTAIN, &m) == ACLCHECK_OK && !m);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_must_exist(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_rel_must_exist((Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_acl_mask(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = pg_class_aclmask((Oid) u0, GetUserId(), (AclMode) u1, ACLMASK_ANY);)
CRT_ACTION(SiftStatus sift_crt_pg_agg_name(const Aggref *agg, uint64 *name, SiftErrBuf *err), *name = (uintptr_t) get_func_name(agg->aggfnoid);)
CRT_ACTION(SiftStatus sift_crt_pg_not_owner(uint64 u0, SiftErrBuf *err), aclcheck_error(ACLCHECK_NOT_OWNER, get_relkind_objtype(get_rel_relkind((Oid) u0)), get_rel_name((Oid) u0));)
CRT_ACTION(SiftStatus sift_crt_pg_access_denied(uint64 u0, SiftErrBuf *err), aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind((Oid) u0)), get_rel_name((Oid) u0));)
CRT_ACTION(SiftStatus sift_crt_pg_open_relation(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (relation_open((Oid) u0, (LOCKMODE) i1));)
CRT_ACTION(SiftStatus sift_crt_pg_try_relation(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (try_relation_open((Oid) u0, (LOCKMODE) i1));)
CRT_ACTION(SiftStatus sift_crt_pg_open_table(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (table_open((Oid) u0, (LOCKMODE) i1));)
CRT_ACTION(SiftStatus sift_crt_pg_try_index(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) (try_index_open((Oid) u0, (LOCKMODE) i1));)
CRT_ACTION(SiftStatus sift_crt_pg_lock_oid(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (LockRelationOid((Oid) u0, (LOCKMODE) i1), (uint64) 1);)
CRT_ACTION(SiftStatus sift_crt_pg_try_lock_oid(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = ConditionalLockRelationOid((Oid) u0, (LOCKMODE) i1);)
CRT_ACTION(SiftStatus sift_crt_pg_prevent_write(const char *p0, SiftErrBuf *err), PreventCommandIfReadOnly(p0), PreventCommandDuringRecovery(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_superuser(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = superuser_arg((Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_is_owner(uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = object_ownercheck(RelationRelationId, (Oid) u1, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_acl_check(uint64 u0, uint64 u1, uint64 u2, uint64 *out_ret, SiftErrBuf *err), *out_ret = (pg_class_aclcheck((Oid) u1, (Oid) u0, (AclMode) u2) == ACLCHECK_OK);)
CRT_BEGIN(SiftStatus sift_crt_pg_inspect_target(uint64 u0, void **out_p0, void **out_p1, uint64 *out_u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	*out_u0 = u0; {
		HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) *out_u0));
		Form_pg_class f;
		if (!HeapTupleIsValid(tup))
		{ *out_ret = 0; goto done; }
		f = (Form_pg_class) GETSTRUCT(tup);
		*out_p0 = pstrdup(NameStr(f->relname));
		*out_p1 = OidIsValid(f->relam) ? get_am_name(f->relam) : NULL;
		*out_u0 = f->relkind == RELKIND_INDEX;
		*out_u1 = f->relkind == RELKIND_PARTITIONED_INDEX;
		ReleaseSysCache(tup);
		{ *out_ret = 1; goto done; }
	}
done: ; CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_check_trigger(void *p0, const char *p1, uint64 *out_ret, SiftErrBuf *err))
	FunctionCallInfo fc = p0;
	TriggerData *td = (TriggerData *) fc->context;
	if (!CALLED_AS_TRIGGER(fc) || !TRIGGER_FIRED_BEFORE(td->tg_event) || !TRIGGER_FIRED_FOR_ROW(td->tg_event))
	{ *out_ret = 1; goto done; }
	*out_ret = RelationGetNamespace(td->tg_relation) != get_namespace_oid("sift", false) || strcmp(RelationGetRelationName(td->tg_relation), strchr(p1, '.') + 1) != 0 ? 2 : 0;
done: ; CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_variadic_args(FunctionCallInfo p0, Datum **p1, Oid **p2, bool **p3, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int64) extract_variadic_args(p0, 0, true, p1, p2, p3);)
CRT_BEGIN(SiftStatus sift_crt_pg_categorize(JsonTypeCategory *p0, Oid *p1, FmgrInfo *p2, MemoryContext p3, uint64 u0, SiftErrBuf *err))
	json_categorize_type((Oid) u0, false, p0, p1);
	if (OidIsValid(*p1))
		fmgr_info_cxt(*p1, p2, p3);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_append_json(StringInfo p0, uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *err))
	text *t = DatumGetTextPP(datum_to_json((Datum) u0, (JsonTypeCategory) u1, (Oid) u2));
	appendBinaryStringInfo(p0, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_escape_json(StringInfo p0, const char *p1, SiftErrBuf *err), escape_json(p0, p1);)
CRT_BEGIN(SiftStatus sift_crt_pg_append_text(StringInfo p0, uint64 u0, SiftErrBuf *err))
	text *t = DatumGetTextPP((Datum) u0);
	appendBinaryStringInfo(p0, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_text_len(const char *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) PointerGetDatum(cstring_to_text_with_len(p1, (int) u0));)
CRT_ACTION(SiftStatus sift_crt_pg_output_call(FmgrInfo *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) OutputFunctionCall(p1, (Datum) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_json_calls(Node *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (OidIsValid(sift_catalog()->json_build_object_func) && crt_jb_calls(p0, NULL));)
CRT_BEGIN(SiftStatus sift_crt_pg_json_swap(Query *p0, SiftErrBuf *err))
	Oid sw = sift_catalog()->json_build_object_func;
	if (OidIsValid(sw) && object_aclcheck(ProcedureRelationId, sw, GetUserId(), ACL_EXECUTE) == ACLCHECK_OK)
		query_tree_mutator(p0, crt_jb_swap, &sw, QTW_DONT_COPY_QUERY);
CRT_END
extern SiftStatus sift_crt_pg_arg_meta(FunctionCallInfo p0, uint64 u0, uint64 u1, uint64 u2, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_arg_meta(FunctionCallInfo p0, uint64 u0, uint64 u1, uint64 u2, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY FmgrInfo *fl = p0->flinfo;
		SiftArgMeta *m = fl->fn_extra;
		TypeCacheEntry *tce;
		if (m != NULL)
		{ *out_ret = (uint64) (uintptr_t) m; goto done; }
		tce = lookup_type_cache((Oid) u0, TYPECACHE_CMP_PROC_FINFO);
		if (!OidIsValid(tce->cmp_proc_finfo.fn_oid))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify a comparison function for type %s", format_type_be((Oid) u0))));
		m = MemoryContextAllocZero(fl->fn_mcxt, sizeof(SiftArgMeta));
		fmgr_info_copy(&m->cmp_fn, &tce->cmp_proc_finfo, fl->fn_mcxt);
		m->cmp_type = (Oid) u0; m->val_type = (Oid) u1;
		m->collation = (Oid) u2;
		get_typlenbyval(m->cmp_type, &m->cmp_len, &m->cmp_byval);
		get_typlenbyval(m->val_type, &m->val_len, &m->val_byval);
		*out_ret = (uint64) (uintptr_t) (fl->fn_extra = m);
done: ;  CRT_FINISH
}
CRT_ACTION(SiftStatus sift_crt_pg_copy_datum(uint64 u0, uint64 u1, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) datumCopy((Datum) u0, u1 != 0, (int16) i1);)
CRT_ACTION(SiftStatus sift_crt_pg_compare_datum(SiftArgState *p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int64) DatumGetInt32(FunctionCall2Coll(&p0->m->cmp_fn, p0->m->collation, (Datum) u0, p0->cmp));)
CRT_BEGIN(SiftStatus sift_crt_pg_arg_init(FunctionCallInfo p0, uint64 *out_ret, SiftErrBuf *err))
	MemoryContext cx;
	SIFT_INVARIANT(AggCheckCallContext(p0, &cx), "sift.arg_max: called outside an aggregate");
	*out_ret = (uint64) (uintptr_t) cx;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_estimate_datum(uint64 u0, uint64 u1, uint64 u2, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = datumEstimateSpace((Datum) u0, u1 != 0, u2 != 0, (int16) i1);)
CRT_BEGIN(SiftStatus sift_crt_pg_serialize_datum(void *p0, uint64 u0, uint64 u1, uint64 u2, int64 i1, uint64 *out_ret, SiftErrBuf *err))
	char *p = p0;
	datumSerialize((Datum) u0, u1 != 0, u2 != 0, (int16) i1, &p);
	*out_ret = (uint64) (uintptr_t) p;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_restore_datum(void *p0, void **out_p0, uint64 *out_u0, uint64 *out_ret, SiftErrBuf *err))
	char *p = p0;
	bool nl = false;
	Datum d = datumRestore(&p, &nl);
	*out_p0 = p;
	*out_u0 = nl;
	*out_ret = (uint64) d;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_analyzer_config(Relation p0, SiftAnalyzerConfig *p1, SiftErrBuf *err), sift_analyzer_config_from_index(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_analyzer_create(const SiftAnalyzerConfig *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) sift_analyzer_create(p0, CurrentMemoryContext);)
CRT_ACTION(SiftStatus sift_crt_pg_tokens(SiftAnalyzer *p0, const char *p1, SiftToken **p2, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int64) sift_analyze_tokens(p0, p1, (int) u0, p2);)
CRT_BEGIN(SiftStatus sift_crt_pg_facet_begin(void *p0, Relation p1, void *p2, Snapshot p3, uint64 u0, SiftErrBuf *err))
	SiftFacetRecheck *r = p0;
	r->index = p2; r->estate = CreateExecutorState();
	r->iinfo = BuildIndexInfo(r->index); r->slot = table_slot_create(p1, NULL);
	sift_vis_begin(&r->vis, p1, p3, r->index, (uint32) u0);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_facet_verify(void *p0, ItemPointer p1, text **p2, uint64 u0, uint64 *out_ret, SiftErrBuf *err))
	SiftFacetRecheck *r = p0;
	Datum v[INDEX_MAX_KEYS];
	bool nl[INDEX_MAX_KEYS];
	if (!sift_vis_fetch(&r->vis, p1, r->slot))
	{ *out_ret = 0; goto done; }
	if (!u0)
	{ *out_ret = 1; goto done; }
	ResetPerTupleExprContext(r->estate);
	GetPerTupleExprContext(r->estate)->ecxt_scantuple = r->slot;
	FormIndexDatum(r->iinfo, r->slot, r->estate, v, nl);
	*p2 = sift_bm25_assemble_doc(r->index, v, nl, CurrentMemoryContext);
	*out_ret = *p2 != NULL;
done: ; CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_facet_end(SiftFacetRecheck *p0, SiftErrBuf *err), sift_vis_end(&p0->vis), ExecDropSingleTupleTableSlot(p0->slot), FreeExecutorState(p0->estate);)
CRT_ACTION(SiftStatus sift_crt_pg_tbm_begin(TIDBitmap *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) sift_tbm_begin(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_tbm_next(SiftTbmIter *p0, BlockNumber *p1, bool *p2, OffsetNumber *p3, int *p4, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_tbm_next(p0, p1, p2, p3, p4);)
CRT_ACTION(SiftStatus sift_crt_pg_tbm_end(SiftTbmIter *p0, SiftErrBuf *err), sift_tbm_end(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_filter_build(const char *p0, SiftErrBuf *err), SIFT_DAMAGE_DATA(NULL, errmsg("%s", p0));)
extern SiftStatus sift_crt_pg_record_reuse(Relation p0, void *p1, uint64 u0, SiftErrBuf *err);
SiftStatus sift_crt_pg_record_reuse(Relation p0, void *p1, uint64 u0, SiftErrBuf *err)
{
	CRT_TRY Relation	rel = p0;
		if (sift_vm_rmgr_active() && RelationNeedsWAL(rel) && XLogStandbyInfoActive()) {
			XLogBeginInsert();
			XLogRegisterData((char *) p1, u0);
			XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_STRUCT_REUSE);
	}  CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_replay_reuse(const RelFileLocator *p0, uint64 u0, SiftErrBuf *err))
	Buffer b = XLogReadBufferExtended(*p0, MAIN_FORKNUM, (BlockNumber) u0, RBM_NORMAL_NO_LOG, InvalidBuffer);
	if (BufferIsValid(b)) {
		LockBufferForCleanup(b);
		UnlockReleaseBuffer(b);
	} CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_invalid_reuse(uint64 u0, SiftErrBuf *err), elog(PANIC, "sift structural reuse: invalid record length %u", (uint32) u0);)
CRT_BEGIN(SiftStatus sift_crt_pg_postwal_fault(SiftErrBuf *err))
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_drop_snap") != NULL)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: the snapshot of the slot cannot be dropped (manifest_drop_snap)"))); /* check-errors: allow */
#endif
CRT_END
CRT_READ(SiftStatus sift_crt_pg_reuse_data(XLogReaderState *p0, void **out_p1, uint64 *out_u0, uint64 *out_ret, SiftErrBuf *err)) XLogReaderState *r = p0;
	*out_p1 = XLogRecGetData(r);
	*out_u0 = XLogRecGetDataLen(r);
	*out_ret = InHotStandby ? 1 : 0;
	return SIFT_STATUS_OK; }
extern SiftStatus sift_crt_pg_epoch_hold(Relation p0, MemoryContext p1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_epoch_hold(Relation p0, MemoryContext p1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY R3EpochHold *h = MemoryContextAlloc(p1, sizeof(R3EpochHold));
		if (!sift_struct_epoch_enter(p0)) {
			pfree(h);
		{ *out_ret = 0; goto done; }
		}
		h->loc = p0->rd_locator;
		h->cb = (MemoryContextCallback) {crt_epoch_hold_cb, h, NULL};
		MemoryContextRegisterResetCallback(p1, &h->cb);
		*out_ret = 1;
done: ;  CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_apply_batch(void *p0, void *p1, void *p2, uint64 u0, void **saved_error, uint64 *out_ret, SiftErrBuf *err))
	MemoryContext cx = CurrentMemoryContext;
	uint32 ho = InterruptHoldoffCount;
	bool ok = true;
	*saved_error = NULL;
	PG_TRY(); {
		((void (*)(void *, SiftCombHdr *const *, uint32)) p0)(p1, (SiftCombHdr *const *) p2, (uint32) u0);
	} PG_CATCH(); {
		InterruptHoldoffCount = ho;
		MemoryContextSwitchTo(cx);
		*saved_error = CopyErrorData();
		FlushErrorState();
		ok = false;
	} PG_END_TRY();
	*out_ret = ok;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_grow_lease(SiftLeaseGrow p0, void *p1, SiftMetaLeaseSlot *p2, uint64 u0, int64 i0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	uint64 g = 0, first = 0;
	uint32 ho = InterruptHoldoffCount;
	PG_TRY(); {
		first = (p0)(p1, u0, &g);
	} PG_CATCH(); {
		if (i0 != 0) {
			InterruptHoldoffCount = Max(InterruptHoldoffCount, ho + 1);
			LWLockRelease(&p2->lock);
		}
		PG_RE_THROW();
	} PG_END_TRY();
	*out_u1 = g;
	*out_ret = first;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_check_interrupts(SiftErrBuf *err), sift_shm_check_interrupts();)
CRT_ACTION(SiftStatus sift_crt_pg_form_tuple(FunctionCallInfo p0, Datum *p1, bool *p2, TupleDesc *p3, uint64 *out_ret, SiftErrBuf *err), *out_ret = (get_call_result_type(p0, NULL, p3), (uint64) HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(*p3), p1, p2)));)
extern SiftStatus sift_crt_pg_limit_defaults(const SiftResource *p0, void *p1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_limit_defaults(const SiftResource *p0, void *p1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY const SiftPhaseInputs *d = p1;
		ArrayBuildState *vals = initArrayResult(INT8OID, CurrentMemoryContext, false);
		char *ids = pstrdup(p0->limits), *nx;
		sift_phase_visit(sift_resource_id(core_progress_read, limit_defaults_visits, count));
		for (char *id = ids; *id; id = nx) {
		nx = strchr(id, ','); nx = nx ? (*nx = '\0', nx + 1) : id + strlen(id);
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
CRT_ACTION(SiftStatus sift_crt_pg_bulk_start(Relation p0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) smgr_bulk_start_rel(p0, (ForkNumber) i1);)
CRT_ACTION(SiftStatus sift_crt_pg_bulk_write(BulkWriteState *p0, BulkWriteBuffer p1, uint64 u0, SiftErrBuf *err), smgr_bulk_write(p0, (BlockNumber) u0, p1, true);)
CRT_ACTION(SiftStatus sift_crt_pg_bulk_finish(BulkWriteState *p0, SiftErrBuf *err), smgr_bulk_finish(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_bulk_buffer(BulkWriteState *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) smgr_bulk_get_buf(p0)->data;)
extern SiftStatus sift_crt_pg_reserve_blocks(Relation p0, void *p1, void *p2, SiftErrBuf *err);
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
CRT_ACTION(SiftStatus sift_crt_pg_publish_dir(SiftWriteTarget *p0, const SiftDirChange *p1, SiftErrBuf *err), sift_dir_publish(p0->index, p1, p0);)
CRT_ACTION(SiftStatus sift_crt_pg_new_locked(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (int) new_locked(p0, (BlockNumber) u0);)
CRT_BEGIN(SiftStatus sift_crt_pg_parallel_create(const char *p0, int64 i1, uint64 *out_u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	*out_u0 = sizeof(WalUsage) * i1;
	*out_u1 = sizeof(BufferUsage) * i1;
	*out_ret = (uint64) (uintptr_t) CreateParallelContext("pg_sift", p0, (int) i1);
CRT_END
#define SIFT_PAR_QUERY_TEXT UINT64CONST(0x5100000000000006)
extern SiftStatus sift_crt_pg_parallel_init(void *p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_parallel_init(void *p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY ParallelContext *pcxt = p0;
		Size *sz = p1;
		Size query_len = debug_query_string ? strlen(debug_query_string) + 1 : 0;
		for (int i = 0; i < (int) i1; i++)
			shm_toc_estimate_chunk(&pcxt->estimator, sz[i]);
		if (query_len)
			shm_toc_estimate_chunk(&pcxt->estimator, query_len);
		shm_toc_estimate_keys(&pcxt->estimator, (int) u0 + (query_len != 0));
		InitializeParallelDSM(pcxt);
		if (pcxt->seg && query_len) {
			char *query = shm_toc_allocate(pcxt->toc, query_len);
			memcpy(query, debug_query_string, query_len);
			shm_toc_insert(pcxt->toc, SIFT_PAR_QUERY_TEXT, query);
		}
		*out_ret = pcxt->seg != NULL; CRT_FINISH
}
CRT_BEGIN(SiftStatus sift_crt_pg_toc_insert(ParallelContext *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err))
	void *p = shm_toc_allocate(p0->toc, u1);
	shm_toc_insert(p0->toc, u0, p);
	*out_ret = (uint64) (uintptr_t) p;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_toc_lookup(shm_toc *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) shm_toc_lookup(p0, u0, u1 != 0);)
CRT_ACTION(SiftStatus sift_crt_pg_parallel_launch(ParallelContext *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (LaunchParallelWorkers(p0), (uint64) p0->nworkers_launched);)
CRT_ACTION(SiftStatus sift_crt_pg_parallel_attach(ParallelContext *p0, SiftErrBuf *err), WaitForParallelWorkersToAttach(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_parallel_destroy(ParallelContext *p0, SiftErrBuf *err), DestroyParallelContext(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_pop_snapshot(uint64 *out_ret, SiftErrBuf *err), *out_ret = ((PopActiveSnapshot(), (uint64) 0));)
CRT_ACTION(SiftStatus sift_crt_pg_drop_snapshot(Snapshot p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((IsMVCCSnapshot(p0) ? (UnregisterSnapshot(p0), (uint64) 0) : 0));)
CRT_ACTION(SiftStatus sift_crt_pg_exit_parallel(uint64 *out_ret, SiftErrBuf *err), *out_ret = ((ExitParallelMode(), (uint64) 0));)
CRT_ACTION(SiftStatus sift_crt_pg_enter_parallel(uint64 *out_ret, SiftErrBuf *err), *out_ret = ((EnterParallelMode(), (uint64) 0));)
CRT_BEGIN(SiftStatus sift_crt_pg_worker_activity(shm_toc *toc, SiftErrBuf *err))
	debug_query_string = shm_toc_lookup(toc, SIFT_PAR_QUERY_TEXT, true);
	pgstat_report_activity(STATE_RUNNING, debug_query_string);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_worker_snapshot(uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((uint64) (uintptr_t) (u0 ? RegisterSnapshot(GetTransactionSnapshot()) : SnapshotAny));)
CRT_ACTION(SiftStatus sift_crt_pg_push_snapshot(uint64 *out_ret, SiftErrBuf *err), *out_ret = ((!ActiveSnapshotSet() ? (PushActiveSnapshot(GetTransactionSnapshot()), (uint64) 1) : 0));)
CRT_ACTION(SiftStatus sift_crt_pg_serialize_snapshot(Snapshot p0, void *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((SerializeSnapshot(p0, (char *) p1), (uint64) 0));)
CRT_READ(SiftStatus sift_crt_pg_snapshot_space(Snapshot p0, uint64 *out_ret, SiftErrBuf *err)) *out_ret = (EstimateSnapshotSpace(p0));
	return SIFT_STATUS_OK; }
CRT_ACTION(SiftStatus sift_crt_pg_register_snapshot(void *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((uint64) (uintptr_t) RegisterSnapshot(p0 ? RestoreSnapshot((char *) p0) : GetTransactionSnapshot()));)
CRT_ACTION(SiftStatus sift_crt_pg_unregister_snapshot(Snapshot p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((UnregisterSnapshot(p0), (uint64) 0));)
CRT_READ(SiftStatus sift_crt_pg_instr_accum(BufferUsage *p0, WalUsage *p1, int64 i2, uint64 *out_ret, SiftErrBuf *err)) InstrAccumParallelQuery(&(p0)[i2], &(p1)[i2]); *out_ret = (p1)[i2].wal_bytes;
	return SIFT_STATUS_OK; }
CRT_READ(SiftStatus sift_crt_pg_instr_start(SiftErrBuf *err)) InstrStartParallelQuery();
	return SIFT_STATUS_OK; }
CRT_READ(SiftStatus sift_crt_pg_instr_end(BufferUsage *p0, WalUsage *p1, SiftErrBuf *err)) InstrEndParallelQuery(&(p0)[ParallelWorkerNumber], &(p1)[ParallelWorkerNumber]);
	return SIFT_STATUS_OK; }
CRT_BEGIN(SiftStatus sift_crt_pg_build_info(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err))
	IndexInfo *ii = BuildIndexInfo(p0);
	ii->ii_Concurrent = u0 != 0;
	*out_ret = (uint64) (uintptr_t) ii;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_space(void *p0, SiftApiSpace *p1, uint64 *out_ret, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	*out_ret = (r->inspect->space(r, p1), (uint64) 0);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_long_words(void *p0, uint64 *out_ret, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	*out_ret = (r->inspect == NULL || r->inspect->long_words == NULL || r->inspect->long_words(r->rel));
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_parts(void *p0, PartRow *p1, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	Snapshot snap = RegisterSnapshot(GetTransactionSnapshot());
	PG_TRY(); {
		if (r->inspect != NULL)
			r->inspect->parts(p1, r->rel);
	} PG_FINALLY(); {
		UnregisterSnapshot(snap);
	} PG_END_TRY();
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_maintain(void *p0, MaintainResult *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	*out_ret = (r->inspect->maintain(r, p1, u0 != 0), (uint64) 0);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_status(void *p0, StatusRow *p1, const SiftApiSpace *p2, uint64 *out_ret, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	*out_ret = (r->inspect->status(p1, r, p2), (uint64) 0);
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_derived_maintain(MaintainResult *p1, uint64 u0, SiftErrBuf *err), sift_derived_maintain((Oid) u0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_base(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_derived_base_oid(p0, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_derived_status(StatusRow *p0, Relation p1, Relation p2, Relation p3, SiftErrBuf *err), sift_derived_status(p0, p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_pace_enter(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = sift_f2_pace_fg_enter((int) i1, (Oid) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_pace_pay(SiftErrBuf *err), sift_f2_pace_pay();)
CRT_ACTION(SiftStatus sift_crt_pg_unapplied(Relation p0, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (sift_tbl_ops_of_major((uint16) u0)->options_unapplied != NULL && sift_tbl_ops_of_major((uint16) u0)->options_unapplied(p0));)
CRT_BEGIN(SiftStatus sift_crt_pg_backlog(void *p0, uint64 *out_ret, SiftErrBuf *err))
	const SiftApiRel *r = p0;
	*out_ret = (r->inspect != NULL && r->inspect->l0_backlog_due != NULL && r->inspect->l0_backlog_due(r->rel));
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_start_tx(SiftErrBuf *err), StartTransactionCommand(), PushActiveSnapshot(GetTransactionSnapshot());)
CRT_ACTION(SiftStatus sift_crt_pg_scan_begin(Relation p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) table_beginscan_catalog(p0, 0, NULL);)
CRT_BEGIN(SiftStatus sift_crt_pg_scan_next(TableScanDesc p0, void *p1, uint64 *out_ret, SiftErrBuf *err))
	HeapTuple t = heap_getnext(p0, ForwardScanDirection);
	*out_ret = t ? (memcpy(p1, GETSTRUCT(t), sizeof(FormData_pg_class)), (uint64) 1) : 0;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_scan_end(TableScanDesc p0, SiftErrBuf *err), table_endscan(p0);)
CRT_BEGIN(SiftStatus sift_crt_pg_index_info(uint64 u0, uint64 *out_u1, uint64 *out_u2, uint64 *out_ret, SiftErrBuf *err))
	HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) u0));
	if (!HeapTupleIsValid(t))
	{ *out_ret = 0; goto done; }
	*out_u1 = ((Form_pg_index) GETSTRUCT(t))->indrelid;
	*out_u2 = ((Form_pg_index) GETSTRUCT(t))->indisvalid && ((Form_pg_index) GETSTRUCT(t))->indisready;
	ReleaseSysCache(t);
	*out_ret = 1;
done: ; CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_conflicts(const LOCKTAG *p0, int64 i1, uint64 *out_ret, SiftErrBuf *err))
	int h;
	pfree(GetLockConflicts(p0, (LOCKMODE) i1, &h));
	*out_ret = h > 0;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_backend_status(int64 i1, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, int64 *out_i2, SiftErrBuf *err))
	const PgBackendStatus *be = &pgstat_get_local_beentry_by_index((int) i1)->backendStatus;
	uint64 u[4] = {be->st_databaseid, be->st_progress_command, be->st_progress_param[PROGRESS_CREATEIDX_INDEX_OID], be->st_progress_param[PROGRESS_CREATEIDX_COMMAND]};
	*out_u0 = u[0]; *out_u1 = u[1]; *out_u2 = u[2]; *out_u3 = u[3];
	*out_i2 = be->st_procpid;
CRT_END
CRT_READ(SiftStatus sift_crt_pg_backend_count(uint64 *out_ret, SiftErrBuf *err)) *out_ret = (uint64) pgstat_fetch_stat_numbackends();
	return SIFT_STATUS_OK; }
CRT_ACTION(SiftStatus sift_crt_pg_lock_status(uint64 *out_ret, SiftErrBuf *err), *out_ret = (uint64) (uintptr_t) GetLockStatusData();)
CRT_ACTION(SiftStatus sift_crt_pg_index_predicate(void *p0, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((bool (*)(Oid, bool)) p0)((Oid) u0, u1 != 0);)
CRT_ACTION(SiftStatus sift_crt_pg_expr_type(const Node *p0, uint64 *out_ret, SiftErrBuf *err), *out_ret = exprType(p0);)
CRT_ACTION(SiftStatus sift_crt_pg_key_fits(uint64 u0, uint64 u1, int64 i1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (sift_col_numeric_key_fits((int) i1, (Datum) u0) && (!u1 || sift_col_numeric_key((int) i1, (Datum) u0, SIFT_COL_ROUND_DOWN) == sift_col_numeric_key((int) i1, (Datum) u0, SIFT_COL_ROUND_UP)));)
CRT_BEGIN(SiftStatus sift_crt_pg_qual_copy(void *p0, uint64 *out_ret, SiftErrBuf *err))
	bool neg = is_notclause(p0);
	Node *arg = sift_strip_relabel(neg ? linitial(((BoolExpr *) p0)->args) : (Node *) p0);
	*out_ret = (uint64) (uintptr_t) (IsA(arg, Var) && exprType(arg) == BOOLOID ? (OpExpr *) make_opclause(BooleanEqualOperator, BOOLOID, false, (Expr *) arg, (Expr *) makeBoolConst(!neg, false), InvalidOid, InvalidOid) : NULL);
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_copy_opexpr(void *p0, void **out_p0, void **out_p1, void **out_p2, uint64 *out_u0, int64 *out_i1, SiftErrBuf *err))
	OpExpr *q = copyObject(p0);
	*out_p0 = q;
	*out_u0 = q->opno;
	*out_i1 = list_length(q->args);
	if (*out_i1 == 2) {
		*out_p1 = linitial(q->args);
		*out_p2 = lsecond(q->args);
	} CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_qual_array(void *p0, void *p1, void *p2, uint64 *out_ret, SiftErrBuf *err))
	OpExpr *q = p0;
	Node **lp = p1, **rp = p2;
	if (IsA(*rp, Var) && IsA(*lp, Const)) {
		q->opno = get_commutator(q->opno);
		if (!OidIsValid(q->opno))
		{ *out_ret = 0; goto done; }
		q->opfuncid = get_opcode(q->opno); q->args = list_make2(*rp, *lp);
		*lp = *rp;
		*rp = lsecond(q->args);
	}
	*out_ret = 1;
done: ; CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_deconstruct_array(ArrayType *p0, uint64 u0, uint64 u1, int64 i1, void **out_p0, void **out_p1, int64 *out_i1, SiftErrBuf *err))
	ArrayType *arr = i1 ? p0 : DatumGetArrayTypeP((Datum) u0);
	int16 len;
	bool bv;
	char al;
	int n = 0;
	Datum *el = NULL;
	bool *nl = NULL;
	get_typlenbyvalalign((Oid) u1, &len, &bv, &al);
	deconstruct_array(arr, (Oid) u1, len, bv, al, &el, &nl, &n);
	*out_p0 = el;
	*out_p1 = nl;
	*out_i1 = n;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_qual_left(void *p0, Node *p1, uint64 *out_ret, SiftErrBuf *err))
	void *cp = copyObject(p0);
	linitial(((ScalarArrayOpExpr *) cp)->args) = sift_strip_relabel(p1);
	*out_ret = (uint64) (uintptr_t) cp;
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_qual_right(void *p0, uint64 *out_ret, SiftErrBuf *err))
	void *cp = copyObject(p0);
	((NullTest *) cp)->arg = (Expr *) sift_strip_relabel((Node *) ((NullTest *) cp)->arg);
	*out_ret = (uint64) (uintptr_t) cp;
CRT_END
CRT_ACTION(SiftStatus sift_crt_pg_par_take(void *p0, void *p1, uint64 u0, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((bool (*)(void *, uint32)) p0)(p1, (uint32) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_par_give(void *p0, void *p1, uint64 u0, SiftErrBuf *err), ((void (*)(void *, uint32)) p0)(p1, (uint32) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_par_done(void *p0, void *p1, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((bool (*)(void *)) p0)(p1);)
CRT_ACTION(SiftStatus sift_crt_pg_par_next(void *p0, void *p1, uint32 *p2, SiftErr *p3, uint64 *out_ret, SiftErrBuf *err), *out_ret = ((bool (*)(void *, uint32 *, SiftErr *)) p0)(p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_par_finish(void *p0, void *p1, SiftErrBuf *err), ((void (*)(void *)) p0)(p1);)
CRT_ACTION(SiftStatus sift_crt_pg_par_ranges(void *p0, void *p1, const SiftParRange *p2, uint64 u0, SiftErrBuf *err), ((void (*)(void *, const SiftParRange *, uint32)) p0)(p1, p2, (uint32) u0);)
CRT_ACTION(SiftStatus sift_crt_pg_par_rethrow(Relation p0, const SiftErr *p1, SiftErrBuf *err), sift_err_rethrow(p0, p1);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_scan(void *p0, void *p1, SiftHybridSink p2, void *p3, SiftErrBuf *err), ((void (*)(void *, SiftHybridSink, void *)) p0)(p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_bridge(void *p0, void *p1, const SiftTidBridge *p2, SiftHybridSink p3, void *p4, SiftHybridStats *p5, SiftErrBuf *err), ((void (*)(void *, const SiftTidBridge *, SiftHybridSink, void *, SiftHybridStats *)) p0)(p1, p2, p3, p4, p5);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_heap(SiftHybridHeapCheck p0, void *p1, uint64 u0, uint64 u1, uint64 *out_ret, SiftErrBuf *err), *out_ret = (p0)(p1, u0, u1 != 0);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_batch(SiftHybridBatchCheck p0, void *p1, const SiftHybridBatch *p2, uint64 *p3, SiftErrBuf *err), (p0)(p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_hit(SiftHybridHitFn p0, void *p1, SiftKey *p2, float4 *p3, uint64 *out_ret, SiftErrBuf *err), *out_ret = (p0)(p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_page(SiftHybridPageFn p0, void *p1, BlockNumber *p2, uint64 *p3, uint64 *out_ret, SiftErrBuf *err), *out_ret = (p0)(p1, p2, p3);)
CRT_ACTION(SiftStatus sift_crt_pg_hybrid_sink(SiftHybridSink p0, void *p1, const SiftHybridBatch *p2, SiftErrBuf *err), (p0)(p1, p2);)
CRT_READ(uint64 sift_crt_pg_spin_init(slock_t *p0))
	SpinLockInit(p0);
	return 0;
}
CRT_READ(uint64 sift_crt_pg_hold_interrupts(void))
	SIFT_SHM_HOLD_INTERRUPTS();
	return 0;
}
CRT_READ(uint64 sift_crt_pg_resume_interrupts(void))
	SIFT_SHM_RESUME_INTERRUPTS();
	return 0;
}
CRT_QUERY(uint64 sift_crt_pg_interrupts(void), return sift_shm_interrupts_pending();)
#ifdef SIFT_TESTING
CRT_QUERY(uint64 sift_crt_pg_limits_check(void), return (uint64) (uintptr_t) crt_limits_check;)
#endif
CRT_QUERY(uint64 sift_crt_pg_epoch_stats(void), return (uint64) (uintptr_t) &sift_struct_epoch_stats;)
CRT_QUERY(uint64 sift_crt_pg_max_backends(void), return (uint64) (int64) MaxBackends;)
CRT_READ(uint64 sift_crt_pg_dhash_fields(SiftShmDHashCtrl *p0, const void *p1))
	SiftShmDHashCtrl *c = p0;
	void *o[6] = {(void *) (uintptr_t) (((uint64) c->val_size << 32) | c->key_size), &c->dsa.lock, &c->dsa.users, &c->dsa.pinned, &c->dsa.handle, (void *) (uintptr_t) MAXIMUM_ALIGNOF};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_READ(uint64 sift_crt_pg_queue_fields(SiftCombQueue *p0, const void *p1))
	SiftCombQueue *q = p0;
	void *o[5] = {&q->lock, &q->wait_head, &q->contend_streak, &q->hot_epoch, &q->appliers};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_READ(uint64 sift_crt_pg_lease_fields(SiftMetaLeaseSlot *p0, const void *p1))
	SiftMetaLeaseSlot *s = p0;
	void *o[13] = {s, &s->seq, &s->locator, &s->live, &s->lock, &s->gen_cur, &s->gen_end, &s->vb_cur, &s->vb_end, &s->pool.word, &s->pool.filling, s->pool.page, &s->tick};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_READ(uint64 sift_crt_pg_shm_layout(const void *p1))
	size_t o[24] = {
		sizeof(LWLock), sizeof(SiftShmDHashCtrl), offsetof(SiftShmDHashCtrl, shard), sizeof(SiftShmDHashShard),
			sizeof(SiftRetiredPools), offsetof(SiftRetiredPools, count), offsetof(SiftRetiredPools, overflow_count), offsetof(SiftRetiredPools, overflow),
			offsetof(SiftRetiredPools, slot), sizeof(SiftRetiredShard), sizeof(SiftMetaLeaseTable), sizeof(SiftMetaLeaseSlot),
			offsetof(SiftMetaLeaseTable, slot), offsetof(SiftMetaLeaseTable, claim), offsetof(SiftMetaLeaseTable, retired), offsetof(SiftMetaLeaseTable, tid_idx),
			offsetof(SiftMetaLeaseTable, extra), offsetof(SiftTidLeaseIdx, unleased_lock), offsetof(SiftTidLeaseIdx, unleased_total), offsetof(SiftTidLeaseIdx, unleased_overflow),
			offsetof(SiftTidLeaseIdx, unleased_used), offsetof(SiftTidLeaseIdx, unleased), PG_CACHE_LINE_SIZE, sizeof(SiftLeaseClaimShard)
	};
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
}
CRT_QUERY(void sift_crt_pg_set_latch(int procno), SetLatch(&ProcGlobal->allProcs[procno].procLatch);)
CRT_READ(uint64 sift_crt_pg_attach_dsa(const void *p0, SiftShmDHashCtrl *p1))
	const SiftCrtDsaAttachReq *r = p0;
	SiftShmDHashCtrl *hc = p1;
	SiftShmDsa *sh = hc ? &hc->dsa : r->shared;
	int tr = hc ? hc->tranche : r->tranche;
	dsa_area *a = sift_shm_dsa_attach(sh, tr, r->local, r->cx, r->registered, r->create && !IsInParallelMode(), r->keep, r->ctx_name, r->test_name, r->leave, r->arg);
	return (uint64) (uintptr_t) a;
}
CRT_QUERY(int sift_crt_pg_lock_count(const LockData *locks), return locks->nelements;)
CRT_READ(Oid sift_crt_pg_lock_entry(const LockData *locks, int index))
	const LOCKTAG *tag = &locks->locks[index].locktag;
	return tag->locktag_type == LOCKTAG_RELATION && tag->locktag_field1 == MyDatabaseId ? tag->locktag_field2 : InvalidOid;
}
CRT_READ(uint64 sift_crt_pg_rel_info(Oid oid, uint64 *p1))
	Relation rel = RelationIdGetRelation(oid);
	uint64 o[5] = {0};
	if (!RelationIsValid(rel)) return 0;
	o[0] = (uint8) rel->rd_rel->relkind;
	o[1] = rel->rd_rel->relhassubclass;
	o[2] = rel->rd_rel->relam;
	o[3] = rel->rd_rel->relhasindex;
	o[4] = (uint64) (uintptr_t) rel;
	return (memcpy((void *) p1, o, sizeof(o)), (uint64) 1);
}
extern uint64 sift_crt_pg_quarantine(uint64 *p1);
uint64 sift_crt_pg_quarantine(uint64 *p1)
{
	QuarShm *q = sift_quar_table();
		bool any = q && (pg_atomic_read_u32(&q->active_count) || pg_atomic_read_u32(&q->nspill));
		for (int j = 0; j < QUAR_LOCAL && !any; j++)
			any = sift_quar_local[j].used;
		return (*p1 = q ? pg_atomic_read_u64(&q->gen) : 0, (uint64) any);
}
CRT_QUERY(uint64 sift_crt_pg_shm_wait(void), return (sift_shm_wait(), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_shm_wait_done(void), return (sift_shm_wait_done(), (uint64) 0);)
CRT_QUERY(void sift_crt_pg_backoff(int tries), sift_shm_backoff(tries);)
CRT_READ(uint64 sift_crt_pg_set_desc(ReturnSetInfo *p0))
	return (uint64) (uintptr_t) p0->setDesc;
}
extern uint64 sift_crt_pg_attr_types(TupleDesc p0, Oid *p1);
uint64 sift_crt_pg_attr_types(TupleDesc p0, Oid *p1)
{
	const TupleDesc d = p0;
		Oid *o = p1;
		for (int k = 0; k < d->natts && o != NULL; k++)
			o[k] = TupleDescAttr(d, k)->atttypid;
		return d->natts;
}
CRT_QUERY(uint64 sift_crt_pg_schema_column(const SiftStoreSchema *p0, int16 att), return ((att > 0 && att <= p0->natts && p0->att_first[att] >= 0) ? (uint64) (uintptr_t) &p0->leaves->cols[p0->att_first[att]] : 0);)
CRT_QUERY(uint64 sift_crt_pg_opfamily(const SiftStoreSchema *p0, int16 att), return p0->att_opfamily[att];)
CRT_READ(uint64 sift_crt_pg_const_fields(const Const *p0, uint64 *p1))
	uint64 *o = p1;
	if ((o[0] = IsA(p0, Const))) {
		o[1] = p0->constisnull;
		o[2] = p0->consttype;
		o[3] = (uint64) p0->constvalue;
	}
	return 0;
}
CRT_READ(uint64 sift_crt_pg_var_fields(Node *p0, uint64 *p1))
	uint64 *o = p1;
	Node *e = sift_strip_relabel(p0);
	if ((o[0] = (e != NULL && IsA(e, Var)))) {
		o[1] = ((Var *) e)->varlevelsup;
		o[2] = (uint16) ((Var *) e)->varattno;
	}
	return 0;
}
CRT_QUERY(uint64 sift_crt_pg_clause_kind(const void *p0), return (nodeTag(p0) == T_Var || nodeTag(p0) == T_BoolExpr ? 1 : nodeTag(p0) == T_OpExpr ? 2 : nodeTag(p0) == T_ScalarArrayOpExpr ? 3 : nodeTag(p0) == T_NullTest ? 4 : 0);)
CRT_QUERY(uint64 sift_crt_pg_opno(const OpExpr *p0), return p0->opno;)
CRT_QUERY(uint64 sift_crt_pg_strip_lhs(OpExpr *p0, Node *p1), return (linitial(p0->args) = sift_strip_relabel(p1), (uint64) 0);)
CRT_READ(uint64 sift_crt_pg_array_fields(ScalarArrayOpExpr *p0, uint64 *p1))
	uint64 *o = p1;
	ScalarArrayOpExpr *sa = p0;
	o[0] = (uint64) (uintptr_t) linitial(sa->args);
	o[1] = (uint64) (uintptr_t) lsecond(sa->args);
	o[2] = ((uint64) sa->useOr << 32) | sa->opno;
	return 0;
}
CRT_QUERY(uint64 sift_crt_pg_null_test(NullTest *p0, void **p1), return (*p1 = p0->arg, (uint64) p0->argisrow);)
CRT_QUERY(uint64 sift_crt_pg_arg(FunctionCallInfo p0, int64 i0), FunctionCallInfo fc = p0; return (uint64) fc->args[i0].value;)
CRT_QUERY(uint64 sift_crt_pg_arg_null(FunctionCallInfo p0, int64 i0), FunctionCallInfo fc = p0; return (uint64) fc->args[i0].isnull;)
CRT_QUERY(uint64 sift_crt_pg_arg_type(FunctionCallInfo p0, int64 i0), FunctionCallInfo fc = p0; return (uint64) get_fn_expr_argtype(fc->flinfo, (int) i0);)
CRT_QUERY(uint64 sift_crt_pg_collation(FunctionCallInfo p0), FunctionCallInfo fc = p0; return (uint64) fc->fncollation;)
CRT_QUERY(uint64 sift_crt_pg_index_ready(Relation p0), return (uint64) p0->rd_index->indisready;)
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
CRT_BEGIN(SiftStatus sift_crt_pg_owner_sql(void *p0, uint64 u0, SiftErrBuf *err))
	const SiftOwnerSql *q = p0;
	Oid rel = (Oid) u0, owner, uid;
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
	PG_TRY(); {
		SPI_connect();
		spi = true;
		SIFT_INVARIANT(SPI_execute_with_args(q->sql, q->nargs, (Oid *) q->types, (Datum *) q->values, q->nulls, q->read_only, q->limit) == q->expect, "sift: could not run a statement as the owner of a relation: %s", q->sql);
		if (q->rows)
			q->rows(q->out);
	} PG_FINALLY(); {
		if (spi)
			SPI_finish();
		if (pushed)
			PopActiveSnapshot();
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	} PG_END_TRY();
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_first_attr(uint64 u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	bool nl = false;
	Datum d = GetAttributeByNum(DatumGetHeapTupleHeader((Datum) u0), 1, &nl);
	*out_u1 = nl;
	*out_ret = (uint64) d;
CRT_END
extern SiftStatus sift_crt_pg_invalidations(void **out_p0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_invalidations(void **out_p0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY SharedInvalidationMessage *ms = NULL;
		bool init_f = false;
		int nm = xactGetCommittedInvalidationMessages(&ms, &init_f), k = 0;
		Oid *out = nm > 0 ? palloc(sizeof(Oid) * (size_t) nm) : NULL;
		for (int j = 0; j < nm; j++)
			if (ms[j].id == SHAREDINVALRELCACHE_ID && ms[j].rc.dbId == MyDatabaseId && OidIsValid(ms[j].rc.relId))
				out[k++] = ms[j].rc.relId;
		if (ms)
			pfree(ms);
		*out_ret = (*out_p0 = out, (uint64) k); CRT_FINISH
}
extern SiftStatus sift_crt_pg_scan_indexes(Relation p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_scan_indexes(Relation p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY ScanKeyData k;
		SysScanDesc sc;
		HeapTuple t;
		uint64 *out = p1;
		int n = 0;
		ScanKeyInit(&k, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) u0));
		sc = systable_beginscan(p0, IndexIndrelidIndexId, true, SnapshotSelf, 1, &k);
		while (HeapTupleIsValid(t = systable_getnext(sc)) && n < (int) i1) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
			out[n * 2] = ((uint64) ix->indislive << 32) | ix->indexrelid;
			out[n * 2 + 1] = HeapTupleHeaderGetXmin(t->t_data);
			n++;
		}
		*out_ret = (systable_endscan(sc), (uint64) n); CRT_FINISH
}
