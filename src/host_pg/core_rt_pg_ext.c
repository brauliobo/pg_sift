/*
 * host_pg/core_rt_pg_ext.c - Irreducible PG leaf primitives, globals, retired shims,
 * and SQL trampolines (Part 2: SHM, SQL/inspect, jsonbuild, argext, tokenize, store/qual, par/hybrid, bounds/limits).
 */
#include "host_pg/ffi_pg.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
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
#include "agg/agg.h"
#include "agg/hybrid/hybrid.h"
#include "agg/refuse.h"
#include "agg/topn/tourn.h"
#include "bm25/doc.h"
#include "bm25/facet/recheck.h"
#include "bm25/runs.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/int.h"
#include "core/catname.h"
#include "core/derived.h"
#include "core/explain.h"
#include "core/f1/store/int.h"
#include "core/f2/vm_xlog.h"
#include "core/inspect.h"
#include "core/phase.h"
#include "core/quarantine/int.h"
#include "core/shm/dsa_attach.h"
#include "core/shm/lease_int.h"
#include "core/shm/struct_epoch.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "table/dispatch.h"
#ifdef SIFT_TESTING
#include "core/test_guc.h"
#include "agg/filter/pivot.h"
#include "agg/first/first.h"
#include "agg/par/rows.h"
#include "agg/plan/lateral_union.h"
#include "agg/vexpr/vexpr.h"
#include "bm25/eval/eval.h"
#include "col/f1/setsum.h"
#include "col/f1/src_meta.h"
#include "col/f2/build/stage.h"
#include "col/f2/compact/adopt.h"
#include "col/f2/point_dir.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/proj/proj.h"
#include "col/f2/tier/tier.h"
#include "col/keystore/keystore.h"
#include "col/shred/shred.h"
#include "col/skip/skip.h"
#include "table/f1/table.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/lock/esc.h"
#endif
#include "core/bounds_eval.h"
typedef struct SiftCrtLeafArgs
{
	void	   *p[8];
	uint64		u[6];
	int64		i[4];
	uint64		ret;
} SiftCrtLeafArgs;
typedef struct SiftArgMeta
{
	Oid			cmp_type, val_type, collation;
	int16		cmp_len, val_len;
	bool		cmp_byval, val_byval;
	FmgrInfo	cmp_fn;
} SiftArgMeta;
typedef struct SiftArgState
{
	SiftArgMeta *m;
	bool		has, val_null;
	Datum		cmp, val;
} SiftArgState;
typedef struct R3EpochHold
{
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
typedef struct R3LimitRow
{
	const char *id, *macro;
	bool		hooked;
} R3LimitRow;
static const R3LimitRow r3_limit_rows[SIFT_LIM_COUNT] = {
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
extern uint64 sift_crt_cb(uint32 id, void *p0, void *p1, int64 i0, int64 i1);
extern SiftStatus sift_crt_sql_fn(uint32 id, FunctionCallInfo fc, Datum *out_d, bool *out_null, SiftErrBuf *err);
/* ---- Preserved SHM/DSA/FC/Quota cross-module C leaves ---- */
#define R3_L(proto, body) extern proto; proto { body; }
R3_L(void sift_shm_host_lwlock_acq(void *l, bool ex), LWLockAcquire((LWLock *) l, ex ? LW_EXCLUSIVE : LW_SHARED))
R3_L(void sift_shm_host_lwlock_rel(void *l), LWLockRelease((LWLock *) l))
R3_L(void sift_shm_host_spin_lock(void *l), SpinLockAcquire((slock_t *) l))
R3_L(void sift_shm_host_spin_unlock(void *l), SpinLockRelease((slock_t *) l))
R3_L(void *sift_shm_host_dsa_addr(void *a, uint64 dp), return dsa_get_address((dsa_area *) a, (dsa_pointer) dp))
R3_L(uint64 sift_shm_host_dsa_alloc_nooom(void *a, size_t b), return dsa_allocate_extended((dsa_area *) a, b, DSA_ALLOC_NO_OOM))
R3_L(uint64 sift_shm_host_dsa_alloc_zero_nooom(void *a, size_t b), return dsa_allocate_extended((dsa_area *) a, b, DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM))
R3_L(void sift_shm_host_dsa_free(void *a, uint64 dp), dsa_free((dsa_area *) a, (dsa_pointer) dp))
R3_L(void sift_shm_host_backoff_no_cfi(uint32 *s), sift_spin_backoff_no_cfi(s))
R3_L(int32 sift_fc_host_my_pid(void), return MyProcPid)
#if PG_VERSION_NUM >= 180000
extern int	sift_r3_explain_ext_id;
int			sift_r3_explain_ext_id;
static const char sift_r3_explain_opt_on;
static explain_per_plan_hook_type r3_prev_per_plan;
static explain_per_node_hook_type r3_prev_per_node;
static void (*r3_rs_per_plan)(void *es);
static void (*r3_rs_per_node)(void *ps, void *es);

static void
r3_opt_sift(ExplainState *es, DefElem *opt, ParseState *ps pg_attribute_unused())
{
	if (defGetBoolean(opt))
	{
		SetExplainExtensionState(es, sift_r3_explain_ext_id, (void *) &sift_r3_explain_opt_on);
		agg_explain_begin();
	}
}

static void
r3_per_plan_hook(PlannedStmt *ps, IntoClause *into, ExplainState *es,
				 const char *qstr, ParamListInfo params, QueryEnvironment *qenv)
{
	if (r3_prev_per_plan)
		r3_prev_per_plan(ps, into, es, qstr, params, qenv);
	if (r3_rs_per_plan)
		r3_rs_per_plan(es);
}

static void
r3_per_node_hook(PlanState *ps, List *anc, const char *rel, const char *pname, ExplainState *es)
{
	if (r3_prev_per_node)
		r3_prev_per_node(ps, anc, rel, pname, es);
	if (r3_rs_per_node)
		r3_rs_per_node(ps, es);
}
#endif

void
sift_r3_pg_explain_init(void (*per_plan)(void *), void (*per_node)(void *, void *))
{
#if PG_VERSION_NUM >= 180000
	sift_r3_explain_ext_id = GetExplainExtensionId("pg_sift");
#if PG_VERSION_NUM >= 190000
	RegisterExtensionExplainOption("sift", r3_opt_sift, GUCCheckBooleanExplainOption);
#else
	RegisterExtensionExplainOption("sift", r3_opt_sift);
#endif
	r3_rs_per_plan = per_plan;
	r3_rs_per_node = per_node;
	r3_prev_per_plan = explain_per_plan_hook;
	explain_per_plan_hook = r3_per_plan_hook;
	r3_prev_per_node = explain_per_node_hook;
	explain_per_node_hook = r3_per_node_hook;
#else
	(void) per_plan;
	(void) per_node;
#endif
}
/* ---- Exit/GUC callbacks ---- */
#ifdef SIFT_TESTING
static bool
r3_limits_check(char **nv, void **ex, GucSource src pg_attribute_unused())
{
	int64 *ov = guc_malloc(LOG, sizeof(int64) * SIFT_LIM_COUNT);
	char em[256] = {0}, eh[256] = {0};
	void *args[5] = {*nv, (void *) r3_limit_rows, (void *) sift_limit_default, ov, em};
	if (ov == NULL)
		return false;
	if (!sift_crt_cb(22, args, eh, SIFT_LIM_COUNT, sizeof(em)))
	{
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
#define R3_SQL_BODY(fn, id) extern PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS); PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { Datum d = 0; bool n = false; SIFT_RS_CALL(NULL, sift_crt_sql_fn(id, fcinfo, &d, &n, &_sift_eb)); if (n) PG_RETURN_NULL(); return d; }
#define R3_SQL(fn, id) PG_FUNCTION_INFO_V1(fn); R3_SQL_BODY(fn, id)
R3_SQL(sift_may_inspect_sql, 20)
R3_SQL(sift_may_inspect_outer, 21)
R3_SQL(sift_require_owner, 22)
R3_SQL(sift_require_select, 23)
R3_SQL_BODY(sift_json_build_object, 24)
R3_SQL(sift_argmax_trans, 25)
R3_SQL(sift_argmin_trans, 26)
R3_SQL(sift_argmax_combine, 27)
R3_SQL(sift_argmin_combine, 28)
R3_SQL(sift_argext_serial, 29)
R3_SQL(sift_argext_deserial, 30)
R3_SQL(sift_argext_final, 31)
R3_SQL_BODY(sift_tokenize, 32)
R3_SQL_BODY(sift_index_format, 33)
R3_SQL(sift_parts, 34)
R3_SQL(sift_space, 35)
R3_SQL(sift_maintain, 36)
R3_SQL(sift_status, 37)
R3_SQL(sift_status_health, 38)
R3_SQL(sift_derived_lag, 39)
R3_SQL(sift_table_options_unapplied, 40)
R3_SQL(sift_l0_backlog_due, 41)
#ifdef SIFT_TESTING
R3_SQL(sift_test_f2_epoch_leave, 42)
R3_SQL(sift_test_f2_epoch_stats, 43)
R3_SQL(sift_test_par_pool_idle, 44)
#endif
/* ---- Retired 6.0 weak SQL shims ---- */
static _Noreturn void
r3_ret_err(const char *s, const char *r)
{
	if (r != NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("%s cannot run before ALTER EXTENSION pg_sift UPDATE TO '6.0'", s), errhint("Run ALTER EXTENSION pg_sift UPDATE TO '6.0'; in this database; %s keeps working after it, and %s is its successor.", s, r)));
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("%s was removed in pg_sift 6.0", s), errhint("See the pg_sift 6.0 upgrade notes for its replacement.")));
}
#define R3_DEF(c, s, r) extern PGDLLEXPORT const Pg_finfo_record *pg_finfo_##c(void); __attribute__((weak)) const Pg_finfo_record *pg_finfo_##c(void) { static const Pg_finfo_record f = {1}; return &f; } extern PGDLLEXPORT Datum c(PG_FUNCTION_ARGS); __attribute__((weak)) Datum c(PG_FUNCTION_ARGS) { r3_ret_err(s, r); }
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
r3_jb_swap(Node *n, void *ctx)
{
	if (!n)
		return NULL;
	SIFT_SKIP_CONST_LIST(n, n);
	n = IsA(n, Query) ? (Node *) query_tree_mutator((Query *) n, r3_jb_swap, ctx, QTW_DONT_COPY_QUERY) : expression_tree_mutator(n, r3_jb_swap, ctx);
	if (IsA(n, FuncExpr) && ((FuncExpr *) n)->funcid == F_JSON_BUILD_OBJECT_ANY)
		((FuncExpr *) n)->funcid = *(Oid *) ctx;
	return n;
}
static bool
r3_jb_calls(Node *n, void *ctx)
{
	if (!n)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Query) ? query_tree_walker((Query *) n, r3_jb_calls, ctx, 0) : ((IsA(n, FuncExpr) && ((FuncExpr *) n)->funcid == F_JSON_BUILD_OBJECT_ANY) || expression_tree_walker(n, r3_jb_calls, ctx));
}
#define R3_CB(sig, body) static void sig { body; }
R3_CB(r3_epoch_hold_cb(void *arg), sift_crt_cb(24, arg, NULL, 0, 0))
/* ---- Part 2 Throwing Leaf Dispatcher (op >= 200) ---- */
extern uint64 sift_crt_leaf_op_ext(uint32 op, SiftCrtLeafArgs *a);
uint64
sift_crt_leaf_op_ext(uint32 op, SiftCrtLeafArgs *a)
{
	switch (op)
	{
		case 200:
			{
				bool m = false;
				return has_privs_of_role((Oid) a->u[0], ROLE_PG_MONITOR) || (OidIsValid((Oid) a->u[1]) && pg_class_aclcheck_ext((Oid) a->u[1], (Oid) a->u[0], ACL_SELECT | ACL_MAINTAIN, &m) == ACLCHECK_OK && !m);
			}
		case 201: return a->i[0] == 0 ? sift_rel_must_exist((Oid) a->u[0]) : a->i[0] == 1 ? pg_class_aclmask((Oid) a->u[0], GetUserId(), (AclMode) a->u[1], ACLMASK_ANY) : a->i[0] == 2 ? (sift_rel_missing((Oid) a->u[0]), (uint64) 0) : (aclcheck_error(a->i[0] == 3 ? ACLCHECK_NOT_OWNER : ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind((Oid) a->u[0])), a->i[0] == 5 ? sift_rel_name((Oid) a->u[0]) : get_rel_name((Oid) a->u[0])), (uint64) 0);
		case 205: return a->i[0] == 4 ? (LockRelationOid((Oid) a->u[0], (LOCKMODE) a->i[1]), (uint64) 1) : a->i[0] == 5 ? ConditionalLockRelationOid((Oid) a->u[0], (LOCKMODE) a->i[1]) : a->i[0] == 6 ? (PreventCommandIfReadOnly((const char *) a->p[0]), PreventCommandDuringRecovery((const char *) a->p[0]), (uint64) 0) : a->i[0] == 7 ? superuser_arg((Oid) a->u[0]) : a->i[0] == 8 ? object_ownercheck(RelationRelationId, (Oid) a->u[1], (Oid) a->u[0]) : a->i[0] == 9 ? (pg_class_aclcheck((Oid) a->u[1], (Oid) a->u[0], (AclMode) a->u[2]) == ACLCHECK_OK) : (uint64) (uintptr_t) (a->i[0] == 0 ? relation_open((Oid) a->u[0], (LOCKMODE) a->i[1]) : a->i[0] == 1 ? try_relation_open((Oid) a->u[0], (LOCKMODE) a->i[1]) : a->i[0] == 2 ? table_open((Oid) a->u[0], (LOCKMODE) a->i[1]) : try_index_open((Oid) a->u[0], (LOCKMODE) a->i[1]));
		case 209:
			{
				HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u[0]));
				Form_pg_class f;
				if (!HeapTupleIsValid(tup))
					return 0;
				f = (Form_pg_class) GETSTRUCT(tup);
				a->p[0] = pstrdup(NameStr(f->relname));
				a->p[1] = OidIsValid(f->relam) ? get_am_name(f->relam) : NULL;
				a->u[0] = f->relkind == RELKIND_INDEX;
				a->u[1] = f->relkind == RELKIND_PARTITIONED_INDEX;
				ReleaseSysCache(tup);
				return 1;
			}
		case 211:
			{
				FunctionCallInfo fc = a->p[0];
				TriggerData *td = (TriggerData *) fc->context;
				if (!CALLED_AS_TRIGGER(fc) || !TRIGGER_FIRED_BEFORE(td->tg_event) || !TRIGGER_FIRED_FOR_ROW(td->tg_event))
					return 1;
				return RelationGetNamespace(td->tg_relation) != get_namespace_oid("sift", false) || strcmp(RelationGetRelationName(td->tg_relation), strchr((const char *) a->p[1], '.') + 1) != 0 ? 2 : 0;
			}
		case 212:
			if (a->i[0] == 1)
			{
				json_categorize_type((Oid) a->u[0], false, (JsonTypeCategory *) a->p[0], (Oid *) a->p[1]);
				if (OidIsValid(*(Oid *) a->p[1]))
					fmgr_info_cxt(*(Oid *) a->p[1], (FmgrInfo *) a->p[2], (MemoryContext) a->p[3]);
				return 0;
			}
			if (a->i[0] == 2 && (a->i[1] == 2 || a->i[1] == 3))
			{
				text *t = DatumGetTextPP(a->i[1] == 2 ? datum_to_json((Datum) a->u[0], (JsonTypeCategory) a->u[1], (Oid) a->u[2]) : (Datum) a->u[0]);
				appendBinaryStringInfo((StringInfo) a->p[0], VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
				return 0;
			}
			if (a->i[0] == 4)
			{
				Oid sw = sift_catalog()->json_build_object_func;
				if (OidIsValid(sw) && object_aclcheck(ProcedureRelationId, sw, GetUserId(), ACL_EXECUTE) == ACLCHECK_OK)
					query_tree_mutator((Query *) a->p[0], r3_jb_swap, &sw, QTW_DONT_COPY_QUERY);
				return 0;
			}
			return a->i[0] == 0 ? (uint64) (int64) extract_variadic_args((FunctionCallInfo) a->p[0], 0, true, (Datum **) a->p[1], (Oid **) a->p[2], (bool **) a->p[3]) : a->i[0] == 3 ? (OidIsValid(sift_catalog()->json_build_object_func) && r3_jb_calls((Node *) a->p[0], NULL)) : a->i[1] == 0 ? (escape_json((StringInfo) a->p[0], (const char *) a->p[1]), (uint64) 0) : a->i[1] == 1 ? (uint64) (uintptr_t) OutputFunctionCall((FmgrInfo *) a->p[1], (Datum) a->u[0]) : (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) a->p[1], (int) a->u[0]));
		case 215:
			if (a->i[0] == 0)
			{
				FmgrInfo *fl = ((FunctionCallInfo) a->p[0])->flinfo;
				SiftArgMeta *m = fl->fn_extra;
				TypeCacheEntry *tce;
				if (m != NULL)
					return (uint64) (uintptr_t) m;
				tce = lookup_type_cache((Oid) a->u[0], TYPECACHE_CMP_PROC_FINFO);
				if (!OidIsValid(tce->cmp_proc_finfo.fn_oid))
					ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify a comparison function for type %s", format_type_be((Oid) a->u[0]))));
				m = MemoryContextAllocZero(fl->fn_mcxt, sizeof(SiftArgMeta));
				fmgr_info_copy(&m->cmp_fn, &tce->cmp_proc_finfo, fl->fn_mcxt);
				m->cmp_type = (Oid) a->u[0];
				m->val_type = (Oid) a->u[1];
				m->collation = (Oid) a->u[2];
				get_typlenbyval(m->cmp_type, &m->cmp_len, &m->cmp_byval);
				get_typlenbyval(m->val_type, &m->val_len, &m->val_byval);
				return (uint64) (uintptr_t) (fl->fn_extra = m);
			}
			if (a->i[0] == 3)
			{
				MemoryContext cx;
				SIFT_INVARIANT(AggCheckCallContext((FunctionCallInfo) a->p[0], &cx), "sift.arg_max: called outside an aggregate");
				return (uint64) (uintptr_t) cx;
			}
			if (a->i[0] == 5)
			{
				char *p = a->p[0];
				datumSerialize((Datum) a->u[0], a->u[1] != 0, a->u[2] != 0, (int16) a->i[1], &p);
				return (uint64) (uintptr_t) p;
			}
			if (a->i[0] == 6)
			{
				char *p = a->p[0];
				bool nl = false;
				Datum d = datumRestore(&p, &nl);
				a->p[0] = p;
				a->u[0] = nl;
				return (uint64) d;
			}
			return a->i[0] == 1 ? (uint64) datumCopy((Datum) a->u[0], a->u[1] != 0, (int16) a->i[1]) : a->i[0] == 2 ? (uint64) (int64) DatumGetInt32(FunctionCall2Coll(&((SiftArgState *) a->p[0])->m->cmp_fn, ((SiftArgState *) a->p[0])->m->collation, (Datum) a->u[0], ((SiftArgState *) a->p[0])->cmp)) : datumEstimateSpace((Datum) a->u[0], a->u[1] != 0, a->u[2] != 0, (int16) a->i[1]);
		case 223:
			if (a->i[0] == 3)
			{
				SiftFacetRecheck *r = a->p[0];
				r->index = a->p[2];
				r->estate = CreateExecutorState();
				r->iinfo = BuildIndexInfo(r->index);
				r->slot = table_slot_create((Relation) a->p[1], NULL);
				sift_vis_begin(&r->vis, (Relation) a->p[1], (Snapshot) a->p[3], r->index, (uint32) a->u[0]);
				return 0;
			}
			if (a->i[0] == 4)
			{
				SiftFacetRecheck *r = a->p[0];
				Datum v[INDEX_MAX_KEYS];
				bool nl[INDEX_MAX_KEYS];
				if (!sift_vis_fetch(&r->vis, (ItemPointer) a->p[1], r->slot))
					return 0;
				if (!a->u[0])
					return 1;
				ResetPerTupleExprContext(r->estate);
				GetPerTupleExprContext(r->estate)->ecxt_scantuple = r->slot;
				FormIndexDatum(r->iinfo, r->slot, r->estate, v, nl);
				*(text **) a->p[2] = sift_bm25_assemble_doc(r->index, v, nl, CurrentMemoryContext);
				return *(text **) a->p[2] != NULL;
			}
			if (a->i[0] == 9)
			{
				SIFT_DAMAGE_DATA(NULL, errmsg("%s", (const char *) a->p[0]));
				return 0;
			}
			return a->i[0] == 0 ? (sift_analyzer_config_from_index((Relation) a->p[0], (SiftAnalyzerConfig *) a->p[1]), (uint64) 0) : a->i[0] == 1 ? (uint64) (uintptr_t) sift_analyzer_create((const SiftAnalyzerConfig *) a->p[0], CurrentMemoryContext) : a->i[0] == 2 ? (uint64) (int64) sift_analyze_tokens((SiftAnalyzer *) a->p[0], (const char *) a->p[1], (int) a->u[0], (SiftToken **) a->p[2]) : a->i[0] == 5 ? (sift_vis_end(&((SiftFacetRecheck *) a->p[0])->vis), ExecDropSingleTupleTableSlot(((SiftFacetRecheck *) a->p[0])->slot), FreeExecutorState(((SiftFacetRecheck *) a->p[0])->estate), (uint64) 0) : a->i[0] == 6 ? (uint64) (uintptr_t) sift_tbm_begin((TIDBitmap *) a->p[0]) : a->i[0] == 7 ? sift_tbm_next((SiftTbmIter *) a->p[0], (BlockNumber *) a->p[1], (bool *) a->p[2], (OffsetNumber *) a->p[3], (int *) a->p[4]) : (sift_tbm_end((SiftTbmIter *) a->p[0]), (uint64) 0);
		case 225:
			if (a->i[0] == 0)
			{
				Relation	rel = (Relation) a->p[0];

				if (sift_vm_rmgr_active() && RelationNeedsWAL(rel) && XLogStandbyInfoActive())
				{
					XLogBeginInsert();
					XLogRegisterData((char *) a->p[1], a->u[0]);
					XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_STRUCT_REUSE);
				}
			}
			else if (a->i[0] == 1)
			{
				Buffer b = XLogReadBufferExtended(*(const RelFileLocator *) a->p[0], MAIN_FORKNUM, (BlockNumber) a->u[0], RBM_NORMAL_NO_LOG, InvalidBuffer);
				if (BufferIsValid(b))
				{
					LockBufferForCleanup(b);
					UnlockReleaseBuffer(b);
				}
			}
			else if (a->i[0] == 2)
				elog(PANIC, "sift structural reuse: invalid record length %u", (uint32) a->u[0]);
			else if (a->i[0] == 4)
			{
				XLogReaderState *r = (XLogReaderState *) a->p[0];

				a->p[1] = XLogRecGetData(r);
				a->u[0] = XLogRecGetDataLen(r);
				return InHotStandby ? 1 : 0;
			}
#ifdef SIFT_TESTING
			else if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_drop_snap") != NULL)
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: the snapshot of the slot cannot be dropped (manifest_drop_snap)"))); /* check-errors: allow */
#endif
			return 0;
		case 231:
			{
				R3EpochHold *h = MemoryContextAlloc((MemoryContext) a->p[1], sizeof(R3EpochHold));
				if (!sift_struct_epoch_enter((Relation) a->p[0]))
				{
					pfree(h);
					return 0;
				}
				h->loc = ((Relation) a->p[0])->rd_locator;
				h->cb = (MemoryContextCallback) {r3_epoch_hold_cb, h, NULL};
				MemoryContextRegisterResetCallback((MemoryContext) a->p[1], &h->cb);
				return 1;
			}
		case 232:
			{
				MemoryContext cx = CurrentMemoryContext;
				uint32 ho = InterruptHoldoffCount;
				bool ok = true;
				*(void **) a->p[3] = NULL;
				PG_TRY();
				{
					((void (*)(void *, SiftCombHdr *const *, uint32)) a->p[0])(a->p[1], (SiftCombHdr *const *) a->p[2], (uint32) a->u[0]);
				}
				PG_CATCH();
				{
					InterruptHoldoffCount = ho;
					MemoryContextSwitchTo(cx);
					*(void **) a->p[3] = CopyErrorData();
					FlushErrorState();
					ok = false;
				}
				PG_END_TRY();
				return ok;
			}
		case 233:
			{
				uint64 g = 0, first = 0;
				uint32 ho = InterruptHoldoffCount;
				PG_TRY();
				{
					first = ((SiftLeaseGrow) a->p[0])(a->p[1], a->u[0], &g);
				}
				PG_CATCH();
				{
					if (a->i[0] != 0)
					{
						InterruptHoldoffCount = Max(InterruptHoldoffCount, ho + 1);
						LWLockRelease(&((SiftMetaLeaseSlot *) a->p[2])->lock);
					}
					PG_RE_THROW();
				}
				PG_END_TRY();
				a->u[1] = g;
				return first;
			}
		case 235: return a->i[0] == 0 ? (sift_shm_check_interrupts(), (uint64) 0) : (get_call_result_type((FunctionCallInfo) a->p[0], NULL, (TupleDesc *) a->p[3]), (uint64) HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(*(TupleDesc *) a->p[3]), (Datum *) a->p[1], (bool *) a->p[2])));
		case 240:
			if (a->i[0] == 1)
			{
				*(SiftPhaseInputs *) a->p[0] = sift_phase_inputs();
				return 0;
			}
			if (a->i[0] == 2)
			{
				*(SiftBoundValue *) a->p[1] = sift_resource_bound((SiftResourceId) a->i[1], (const SiftPhaseInputs *) a->p[0]);
				return 0;
			}
			{
				const SiftPhaseInputs *d = a->p[1];
				ArrayBuildState *vals = initArrayResult(INT8OID, CurrentMemoryContext, false);
				char *ids = pstrdup(((const SiftResource *) a->p[0])->limits), *nx;
				sift_phase_visit(sift_resource_id(core_progress_read, limit_defaults_visits, count));
				for (char *id = ids; *id; id = nx)
				{
					nx = strchr(id, ',');
					nx = nx ? (*nx = '\0', nx + 1) : id + strlen(id);
#define X(name) if (strcmp(id, #name) == 0) accumArrayResult(vals, Int64GetDatum(d->lim_##name.value), false, INT8OID, CurrentMemoryContext);
					SIFT_BOUND_LIMITS(X)
#undef X
				}
				return (uint64) makeArrayResult(vals, CurrentMemoryContext);
			}
		case 245:
			if (a->i[0] == 5)
			{
				Relation rel = (Relation) a->p[0];
				SMgrRelation srel = RelationGetSmgr(rel);
				BlockNumber blks[2] = {SIFT_METAPAGE_BLKNO, SIFT_DIRECTORY_BLKNO};
				Page pgs[2] = {a->p[1], a->p[2]};
				MyProc->delayChkptFlags |= DELAY_CHKPT_START;
				PG_TRY();
				{
					if (RelationNeedsWAL(rel))
					{
						log_newpages(&srel->smgr_rlocator.locator, MAIN_FORKNUM, 2, blks, pgs, true);
						XLogFlush(PageGetLSN(pgs[1]));
					}
					for (int i = 0; i < 2; i++)
					{
						sift_page_set_checksum(pgs[i], blks[i]);
						smgrextend(srel, MAIN_FORKNUM, blks[i], pgs[i], false);
					}
				}
				PG_FINALLY();
				{
					MyProc->delayChkptFlags &= ~DELAY_CHKPT_START;
				}
				PG_END_TRY();
				return 0;
			}
			if (a->i[0] == 6)
			{
				Buffer mb = lock_meta((Relation) a->p[0], SIFT_BUF_LOCK_EXCLUSIVE);
				uint32 got = 0;
				BlockNumber s = a->i[1] ? alloc_blocks_below((Relation) a->p[0], mb, (uint32) a->u[0], (uint32) a->u[1], (BlockNumber) a->u[2], &got) : alloc_blocks((Relation) a->p[0], mb, (uint32) a->u[0], (uint32) a->u[1], &got);
				UnlockReleaseBuffer(mb);
				a->u[3] = got;
				return s;
			}
			return a->i[0] == 0 ? (uint64) (uintptr_t) smgr_bulk_start_rel((Relation) a->p[0], (ForkNumber) a->i[1]) : a->i[0] == 1 ? (smgr_bulk_write((BulkWriteState *) a->p[0], (BlockNumber) a->u[0], (BulkWriteBuffer) a->p[1], true), (uint64) 0) : a->i[0] == 2 ? (smgr_bulk_finish((BulkWriteState *) a->p[0]), (uint64) 0) : a->i[0] == 3 ? (uint64) (uintptr_t) smgr_bulk_get_buf((BulkWriteState *) a->p[0])->data : a->i[0] == 4 ? smgrnblocks(RelationGetSmgr((Relation) a->p[0]), (ForkNumber) a->i[1]) : a->i[0] == 7 ? (store_update((Relation) a->p[0], &(SiftDirChange) {.release = a->p[1], .nrelease = (int) a->i[1], .extra = InvalidBuffer}, false, NULL), (uint64) 0) : a->i[0] == 8 ? (sift_dir_publish(((SiftWriteTarget *) a->p[0])->index, (const SiftDirChange *) a->p[1], (SiftWriteTarget *) a->p[0]), (uint64) 0) : a->i[0] == 9 ? (uint64) (int) new_locked((Relation) a->p[0], (BlockNumber) a->u[0]) : (UnlockReleaseBuffer(sift_alloc_page((Relation) a->p[0], SIFT_PT_FREE, 0)), (uint64) 0);
		case 248:
			if (a->i[0] == 1)
			{
				ParallelContext *pcxt = a->p[0];
				Size *sz = a->p[1];
				for (int i = 0; i < (int) a->i[1]; i++)
					shm_toc_estimate_chunk(&pcxt->estimator, sz[i]);
				shm_toc_estimate_keys(&pcxt->estimator, (int) a->u[0]);
				InitializeParallelDSM(pcxt);
				return pcxt->seg != NULL;
			}
			if (a->i[0] == 2)
			{
				void *p = shm_toc_allocate(((ParallelContext *) a->p[0])->toc, a->u[1]);
				shm_toc_insert(((ParallelContext *) a->p[0])->toc, a->u[0], p);
				return (uint64) (uintptr_t) p;
			}
			if (a->i[0] == 9)
			{
				IndexInfo *ii = BuildIndexInfo((Relation) a->p[0]);
				ii->ii_Concurrent = a->u[0] != 0;
				return (uint64) (uintptr_t) ii;
			}
			if (a->i[0] == 0)
			{
				a->u[0] = sizeof(WalUsage) * a->i[1];
				a->u[1] = sizeof(BufferUsage) * a->i[1];
				return (uint64) (uintptr_t) CreateParallelContext("pg_sift", (const char *) a->p[0], (int) a->i[1]);
			}
			if (a->i[0] == 8)
			{
				BufferUsage *buffers = a->p[0];
				WalUsage *wal = a->p[1];
				if (a->i[1] == 0)
					InstrStartParallelQuery();
				else if (a->i[1] == 1)
					InstrEndParallelQuery(&buffers[ParallelWorkerNumber], &wal[ParallelWorkerNumber]);
				else
				{
					InstrAccumParallelQuery(&buffers[a->i[2]], &wal[a->i[2]]);
					return wal[a->i[2]].wal_bytes;
				}
				return 0;
			}
			return a->i[0] == 3 ? (uint64) (uintptr_t) shm_toc_lookup((shm_toc *) a->p[0], a->u[0], a->u[1] != 0) : a->i[0] == 4 ? (LaunchParallelWorkers((ParallelContext *) a->p[0]), (uint64) ((ParallelContext *) a->p[0])->nworkers_launched) : a->i[0] == 5 ? (WaitForParallelWorkersToAttach((ParallelContext *) a->p[0]), (uint64) 0) : a->i[0] == 6 ? (DestroyParallelContext((ParallelContext *) a->p[0]), (uint64) 0) : (a->i[1] == 0 ? (EnterParallelMode(), (uint64) 0) : a->i[1] == 1 ? (ExitParallelMode(), (uint64) 0) : a->i[1] == 2 ? (!ActiveSnapshotSet() ? (PushActiveSnapshot(GetTransactionSnapshot()), (uint64) 1) : 0) : a->i[1] == 3 ? (PopActiveSnapshot(), (uint64) 0) : a->i[1] == 4 ? (uint64) (uintptr_t) RegisterSnapshot(a->p[0] ? RestoreSnapshot((char *) a->p[0]) : GetTransactionSnapshot()) : a->i[1] == 5 ? (UnregisterSnapshot((Snapshot) a->p[0]), (uint64) 0) : a->i[1] == 6 ? EstimateSnapshotSpace((Snapshot) a->p[0]) : a->i[1] == 8 ? (uint64) (uintptr_t) (a->u[0] ? RegisterSnapshot(GetTransactionSnapshot()) : SnapshotAny) : a->i[1] == 9 ? (IsMVCCSnapshot((Snapshot) a->p[0]) ? (UnregisterSnapshot((Snapshot) a->p[0]), (uint64) 0) : 0) : (SerializeSnapshot((Snapshot) a->p[0], (char *) a->p[1]), (uint64) 0));
		case 250:
			{
				const SiftApiRel *r = a->p[0];
				if (a->i[0] == 2)
				{
					Snapshot snap = RegisterSnapshot(GetTransactionSnapshot());
					PG_TRY();
					{
						if (r->inspect != NULL)
							r->inspect->parts((PartRow *) a->p[1], r->rel);
					}
					PG_FINALLY();
					{
						UnregisterSnapshot(snap);
					}
					PG_END_TRY();
					return 0;
				}
				return a->i[0] == 0 ? (r->inspect->space(r, (SiftApiSpace *) a->p[1]), (uint64) 0) : a->i[0] == 1 ? (r->inspect == NULL || r->inspect->long_words == NULL || r->inspect->long_words(r->rel)) : a->i[0] == 3 ? (r->inspect->maintain(r, (MaintainResult *) a->p[1], a->u[0] != 0), (uint64) 0) : a->i[0] == 4 ? (r->inspect->status((StatusRow *) a->p[1], r, (const SiftApiSpace *) a->p[2]), (uint64) 0) : a->i[0] == 5 ? (sift_derived_maintain((Oid) a->u[0], (MaintainResult *) a->p[1]), (uint64) 0) : a->i[0] == 6 ? sift_derived_base_oid((Relation) a->p[0], (Oid) a->u[0]) : a->i[0] == 7 ? (sift_derived_status((StatusRow *) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (Relation) a->p[3]), (uint64) 0) : a->i[0] == 8 ? sift_f2_pace_fg_enter((int) a->i[1], (Oid) a->u[0]) : a->i[0] == 9 ? (sift_f2_pace_pay(), (uint64) 0) : a->i[0] == 10 ? (sift_tbl_ops_of_major((uint16) a->u[0])->options_unapplied != NULL && sift_tbl_ops_of_major((uint16) a->u[0])->options_unapplied((Relation) a->p[0])) : (r->inspect != NULL && r->inspect->l0_backlog_due != NULL && r->inspect->l0_backlog_due(r->rel));
			}
		case 264:
			if (a->i[0] == 2)
			{
				HeapTuple t = heap_getnext((TableScanDesc) a->p[0], ForwardScanDirection);
				return t ? (memcpy(a->p[1], GETSTRUCT(t), sizeof(FormData_pg_class)), (uint64) 1) : 0;
			}
			if (a->i[0] == 4)
			{
				HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) a->u[0]));
				if (!HeapTupleIsValid(t))
					return 0;
				a->u[1] = ((Form_pg_index) GETSTRUCT(t))->indrelid;
				a->u[2] = ((Form_pg_index) GETSTRUCT(t))->indisvalid && ((Form_pg_index) GETSTRUCT(t))->indisready;
				ReleaseSysCache(t);
				return 1;
			}
			if (a->i[0] == 5)
			{
				int h;
				pfree(GetLockConflicts((const LOCKTAG *) a->p[0], (LOCKMODE) a->i[1], &h));
				return h > 0;
			}
			if (a->i[0] == 6 && a->i[1] >= 0)
			{
				const PgBackendStatus *be = &pgstat_get_local_beentry_by_index((int) a->i[1])->backendStatus;
				uint64 u[4] = {be->st_databaseid, be->st_progress_command, be->st_progress_param[PROGRESS_CREATEIDX_INDEX_OID], be->st_progress_param[PROGRESS_CREATEIDX_COMMAND]};
				memcpy(a->u, u, sizeof(u));
				a->i[2] = be->st_procpid;
				return 0;
			}
			return a->i[0] == 0 ? (StartTransactionCommand(), PushActiveSnapshot(GetTransactionSnapshot()), (uint64) 0) : a->i[0] == 1 ? (uint64) (uintptr_t) table_beginscan_catalog((Relation) a->p[0], 0, NULL) : a->i[0] == 3 ? (table_endscan((TableScanDesc) a->p[0]), (uint64) 0) : a->i[0] == 6 ? (uint64) pgstat_fetch_stat_numbackends() : (uint64) (uintptr_t) GetLockStatusData();
		case 290:
			if (a->i[0] == 4 || a->i[0] == 7 || a->i[0] == 8)
			{
				void *cp = copyObject(a->p[0]);
				if (a->i[0] == 4)
				{
					OpExpr *q = cp;
					a->p[0] = q;
					a->u[0] = q->opno;
					a->i[1] = list_length(q->args);
					if (a->i[1] == 2)
					{
						a->p[1] = linitial(q->args);
						a->p[2] = lsecond(q->args);
					}
					return 0;
				}
				if (a->i[0] == 7)
					linitial(((ScalarArrayOpExpr *) cp)->args) = sift_strip_relabel((Node *) a->p[1]);
				else
					((NullTest *) cp)->arg = (Expr *) sift_strip_relabel((Node *) ((NullTest *) cp)->arg);
				return (uint64) (uintptr_t) cp;
			}
			if (a->i[0] == 5)
			{
				OpExpr *q = a->p[0];
				Node **lp = a->p[1], **rp = a->p[2];
				if (IsA(*rp, Var) && IsA(*lp, Const))
				{
					q->opno = get_commutator(q->opno);
					if (!OidIsValid(q->opno))
						return 0;
					q->opfuncid = get_opcode(q->opno);
					q->args = list_make2(*rp, *lp);
					*lp = *rp;
					*rp = lsecond(q->args);
				}
				return 1;
			}
			if (a->i[0] == 6)
			{
				ArrayType *arr = a->i[1] ? (ArrayType *) a->p[0] : DatumGetArrayTypeP((Datum) a->u[0]);
				int16 len;
				bool bv;
				char al;
				int n = 0;
				Datum *el = NULL;
				bool *nl = NULL;
				get_typlenbyvalalign((Oid) a->u[1], &len, &bv, &al);
				deconstruct_array(arr, (Oid) a->u[1], len, bv, al, &el, &nl, &n);
				a->p[0] = el;
				a->p[1] = nl;
				a->i[1] = n;
				return 0;
			}
			if (a->i[0] == 3)
			{
				bool neg = is_notclause(a->p[0]);
				Node *arg = sift_strip_relabel(neg ? linitial(((BoolExpr *) a->p[0])->args) : (Node *) a->p[0]);
				return (uint64) (uintptr_t) (IsA(arg, Var) && exprType(arg) == BOOLOID ? (OpExpr *) make_opclause(BooleanEqualOperator, BOOLOID, false, (Expr *) arg, (Expr *) makeBoolConst(!neg, false), InvalidOid, InvalidOid) : NULL);
			}
			return a->i[0] == 0 ? ((bool (*)(Oid, bool)) a->p[0])((Oid) a->u[0], a->u[1] != 0) : a->i[0] == 1 ? exprType((const Node *) a->p[0]) : (sift_col_numeric_key_fits((int) a->i[1], (Datum) a->u[0]) && (!a->u[1] || sift_col_numeric_key((int) a->i[1], (Datum) a->u[0], SIFT_COL_ROUND_DOWN) == sift_col_numeric_key((int) a->i[1], (Datum) a->u[0], SIFT_COL_ROUND_UP)));
		case 320: return a->i[0] == 0 ? ((bool (*)(void *, uint32)) a->p[0])(a->p[1], (uint32) a->u[0]) : a->i[0] == 1 ? (((void (*)(void *, uint32)) a->p[0])(a->p[1], (uint32) a->u[0]), (uint64) 0) : a->i[0] == 2 ? ((bool (*)(void *)) a->p[0])(a->p[1]) : a->i[0] == 3 ? ((bool (*)(void *, uint32 *, SiftErr *)) a->p[0])(a->p[1], (uint32 *) a->p[2], (SiftErr *) a->p[3]) : a->i[0] == 4 ? (((void (*)(void *)) a->p[0])(a->p[1]), (uint64) 0) : a->i[0] == 5 ? (((void (*)(void *, const SiftParRange *, uint32)) a->p[0])(a->p[1], (const SiftParRange *) a->p[2], (uint32) a->u[0]), (uint64) 0) : (sift_err_rethrow((Relation) a->p[0], (const SiftErr *) a->p[1]), (uint64) 0);
		case 330: return a->i[0] == 0 ? (((void (*)(void *, SiftHybridSink, void *)) a->p[0])(a->p[1], (SiftHybridSink) a->p[2], a->p[3]), (uint64) 0) : a->i[0] == 1 ? (((void (*)(void *, const SiftTidBridge *, SiftHybridSink, void *, SiftHybridStats *)) a->p[0])(a->p[1], (const SiftTidBridge *) a->p[2], (SiftHybridSink) a->p[3], a->p[4], (SiftHybridStats *) a->p[5]), (uint64) 0) : a->i[0] == 2 ? ((SiftHybridHeapCheck) a->p[0])(a->p[1], a->u[0], a->u[1] != 0) : a->i[0] == 3 ? (((SiftHybridBatchCheck) a->p[0])(a->p[1], (const SiftHybridBatch *) a->p[2], (uint64 *) a->p[3]), (uint64) 0) : a->i[0] == 4 ? ((SiftHybridHitFn) a->p[0])(a->p[1], (SiftKey *) a->p[2], (float4 *) a->p[3]) : a->i[0] == 5 ? ((SiftHybridPageFn) a->p[0])(a->p[1], (BlockNumber *) a->p[2], (uint64 *) a->p[3]) : (((SiftHybridSink) a->p[0])(a->p[1], (const SiftHybridBatch *) a->p[2]), (uint64) 0);
		default: return 0;
	}
}
/* ---- Part 2 Non-Throwing Leaf Query Dispatcher (op >= 200) ---- */
typedef struct SiftCrtDsaAttachReq
{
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
extern uint64 sift_crt_leaf_query_ext(uint32 op, const void *p0, const void *p1, int64 i0);
uint64
sift_crt_leaf_query_ext(uint32 op, const void *p0, const void *p1, int64 i0)
{
	switch (op)
	{
		case 200:
			if (i0 == 10)
			{
				SiftShmDHashCtrl *c = (SiftShmDHashCtrl *) p0;
				void *o[6] = {(void *) (uintptr_t) (((uint64) c->val_size << 32) | c->key_size), &c->dsa.lock, &c->dsa.users, &c->dsa.pinned, &c->dsa.handle, (void *) (uintptr_t) MAXIMUM_ALIGNOF};
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
			}
			if (i0 == 11)
			{
				SiftCombQueue *q = (SiftCombQueue *) p0;
				void *o[5] = {&q->lock, &q->wait_head, &q->contend_streak, &q->hot_epoch, &q->appliers};
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
			}
			if (i0 == 12)
			{
				SiftMetaLeaseSlot *s = (SiftMetaLeaseSlot *) p0;
				void *o[13] = {s, &s->seq, &s->locator, &s->live, &s->lock, &s->gen_cur, &s->gen_end, &s->vb_cur, &s->vb_end, &s->pool.word, &s->pool.filling, s->pool.page, &s->tick};
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 0);
			}
			if (i0 == 13)
			{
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
			if (i0 == 14)
			{
				SetLatch(&ProcGlobal->allProcs[(int) (intptr_t) p0].procLatch);
				return 0;
			}
			if (i0 == 15)
			{
				const SiftCrtDsaAttachReq *r = p0;
				SiftShmDHashCtrl *hc = (SiftShmDHashCtrl *) p1;
				SiftShmDsa *sh = hc ? &hc->dsa : r->shared;
				int tr = hc ? hc->tranche : r->tranche;
				dsa_area *a = sift_shm_dsa_attach(sh, tr, r->local, r->cx, r->registered, r->create && !IsInParallelMode(), r->keep, r->ctx_name, r->test_name, r->leave, r->arg);
				return (uint64) (uintptr_t) a;
			}
			if (i0 == 16)
			{
				const LockData *ld = p0;
				if (p1 == NULL)
					return (uint64) ld->nelements;
				const LockInstanceData *e = &ld->locks[(int) (intptr_t) p1];
				return e->locktag.locktag_type == LOCKTAG_RELATION && e->locktag.locktag_field1 == MyDatabaseId ? e->locktag.locktag_field2 : 0;
			}
			if (i0 == 18)
			{
				QuarShm *q = sift_quar_table();
				bool any = q && (pg_atomic_read_u32(&q->active_count) || pg_atomic_read_u32(&q->nspill));
				for (int j = 0; j < QUAR_LOCAL && !any; j++)
					any = sift_quar_local[j].used;
				return (*(uint64 *) p1 = q ? pg_atomic_read_u64(&q->gen) : 0, (uint64) any);
			}
			if (i0 == 17)
			{
				Relation rel = RelationIdGetRelation((Oid) (uintptr_t) p0);
				uint64 o[5] = {0};
				if (!RelationIsValid(rel))
					return 0;
				o[0] = (uint8) rel->rd_rel->relkind;
				o[1] = rel->rd_rel->relhassubclass;
				o[2] = rel->rd_rel->relam;
				o[3] = rel->rd_rel->relhasindex;
				o[4] = (uint64) (uintptr_t) rel;
				return (memcpy((void *) p1, o, sizeof(o)), (uint64) 1);
			}
			if (i0 == 0)
			{
				SpinLockInit((slock_t *) p0);
				return 0;
			}
			if (i0 == 1)
			{
				SIFT_SHM_HOLD_INTERRUPTS();
				return 0;
			}
			if (i0 == 2)
			{
				SIFT_SHM_RESUME_INTERRUPTS();
				return 0;
			}
			if (i0 == 19)
				return (sift_shm_wait(), (uint64) 0);
			if (i0 == 20)
				return (sift_shm_wait_done(), (uint64) 0);
			if (i0 == 21)
				return (sift_shm_backoff((int) (intptr_t) p0), (uint64) 0);
			return i0 == 3 ? sift_shm_interrupts_pending() : i0 == 8 ? (uint64) (uintptr_t) &sift_struct_epoch_stats : i0 == 9 ? (uint64) (int64) MaxBackends :
#ifdef SIFT_TESTING
				(uint64) (uintptr_t) r3_limits_check;
#else
				0;
#endif
		case 260:
			if (i0 == 0)
				return (uint64) (uintptr_t) ((ReturnSetInfo *) p0)->setDesc;
			if (i0 == 1)
			{
				const TupleDesc d = (TupleDesc) p0;
				Oid *o = (Oid *) p1;
				for (int k = 0; k < d->natts && o != NULL; k++)
					o[k] = TupleDescAttr(d, k)->atttypid;
				return d->natts;
			}
			if (i0 == 4 || i0 == 7 || i0 == 11)
			{
				uint64 *o = (uint64 *) p1;
				if (i0 == 4 && (o[0] = IsA(p0, Const)))
				{
					o[1] = ((const Const *) p0)->constisnull;
					o[2] = ((const Const *) p0)->consttype;
					o[3] = (uint64) ((const Const *) p0)->constvalue;
				}
				else if (i0 == 7)
				{
					Node *e = sift_strip_relabel((Node *) p0);
					if ((o[0] = (e != NULL && IsA(e, Var))))
					{
						o[1] = ((Var *) e)->varlevelsup;
						o[2] = (uint16) ((Var *) e)->varattno;
					}
				}
				else if (i0 == 11)
				{
					ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) p0;
					o[0] = (uint64) (uintptr_t) linitial(sa->args);
					o[1] = (uint64) (uintptr_t) lsecond(sa->args);
					o[2] = ((uint64) sa->useOr << 32) | sa->opno;
				}
				return 0;
			}
			return i0 == 2 ? (((int16) (intptr_t) p1 > 0 && (int16) (intptr_t) p1 <= ((const SiftStoreSchema *) p0)->natts && ((const SiftStoreSchema *) p0)->att_first[(int16) (intptr_t) p1] >= 0) ? (uint64) (uintptr_t) &((const SiftStoreSchema *) p0)->leaves->cols[((const SiftStoreSchema *) p0)->att_first[(int16) (intptr_t) p1]] : 0) : i0 == 3 ? ((const SiftStoreSchema *) p0)->att_opfamily[(int16) (intptr_t) p1] : i0 == 8 ? (nodeTag(p0) == T_Var || nodeTag(p0) == T_BoolExpr ? 1 : nodeTag(p0) == T_OpExpr ? 2 : nodeTag(p0) == T_ScalarArrayOpExpr ? 3 : nodeTag(p0) == T_NullTest ? 4 : 0) : i0 == 9 ? ((const OpExpr *) p0)->opno : i0 == 10 ? (linitial(((OpExpr *) p0)->args) = sift_strip_relabel((Node *) p1), (uint64) 0) : (*(void **) p1 = ((NullTest *) p0)->arg, (uint64) ((NullTest *) p0)->argisrow);
		case 340:
			{
				FunctionCallInfo fc = (FunctionCallInfo) p0;
				return i0 >= 0 && i0 < 100 ? (uint64) fc->args[i0].value : i0 >= 100 && i0 < 200 ? (uint64) fc->args[i0 - 100].isnull : i0 >= 300 && i0 < 400 ? (uint64) get_fn_expr_argtype(fc->flinfo, (int) (i0 - 300)) : i0 == 200 ? fc->fncollation : i0 == 400 ? (uint64) (uintptr_t) fc->resultinfo : i0 == 401 ? ((Relation) p0)->rd_index->indisready :
#ifdef SIFT_TESTING
					i0 == 402 ? (uint64) (uintptr_t) &r3_limit_rows : i0 == 403 ? (uint64) (uintptr_t) &sift_limit_default : i0 == 404 ? (uint64) (uintptr_t) &sift_limit_eff : SIFT_LIM_COUNT;
#else
					0;
#endif
			}
		default: return 0;
	}
}
