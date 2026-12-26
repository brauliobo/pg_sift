/*
 * host_pg/plan_maint_pg.c - Thin PG C-API leaf primitives, PG-version helpers,
 * and hook/callback trampolines for planner Rust modules (`plan_pg_ffi`).
 */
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
#include "agg/cost/cost.h"
#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/explain.h"
#include "agg/fuse/keys.h"
#include "agg/gj_bits.h"
#include "agg/join/par.h"
#include "agg/join/plan.h"
#include "agg/part_prune.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/part.h"
#include "agg/plan/rows.h"
#include "agg/qual/qual.h"
#include "agg/scope/ext.h"
#include "agg/scope/route.h"
#include "agg/star/cost.h"
#include "agg/star/keys.h"
#include "agg/star/lazy.h"
#include "agg/star/radix.h"
#include "agg/stats.h"
#include "agg/two/two.h"
#include "agg/unnest/jsonb.h"
#include "col/am/preds.h"
#include "col/keystore/keystore.h"
#include "core/int_key.h"
#include "core/shm/budget.h"
#include "host_pg/plan_bridge.h"

typedef struct SiftPmLeafArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftPmLeafArgs;

typedef struct PlanHookCtx {
	SIFT_PLANNER_SAVED;
} PlanHookCtx;

typedef struct FuseRegSlot {
	MemoryContextCallback cb;
	void	   *estate;
	SiftAggFuseReg reg;
} FuseRegSlot;

planner_hook_type cte_prev_planner_hook;

extern SiftStatus sift_plan_leaf_op(uint32 op, SiftPmLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_plan_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0);
extern void *sift_rs_plan_statement(void *parse, void *pctx);
extern void *sift_rs_plan_length_vars_node(void *node, void *plan);
extern bool sift_rs_plan_grain_walker_node(void *node, void *ctx);
extern bool sift_rs_plan_distinct_walker_node(void *node, void *ctx);
extern bool sift_rs_plan_fuse_visit_deps_node(void *ps, void *ctx);
extern void sift_rs_plan_fuse_reg_gone(void *estate);
extern void sift_rs_plan_jpar_guard_exit(void);
#ifdef SIFT_TESTING
extern uint64 sift_rs_star_dict_hash_bytes(bool reset);
#endif

static uint64 f64_u64(double v) {
	uint64		b = 0;
	memcpy(&b, &v, sizeof(b));
	return b;
}
static double u64_f64(uint64 b) {
	double		v = 0.0;
	memcpy(&v, &b, sizeof(v));
	return v;
}
static uint64 bms_u64(const Bitmapset *bms) {
	uint64		mask = 0;
	int			m = -1;
	while ((m = bms_next_member(bms, m)) >= 0)
		if (m < 64)
			mask |= UINT64CONST(1) << m;
	return mask;
}
SiftRsPgCaps sift_pg_plan_caps(void) {
	SiftRsPgCaps c = {.pg_major = (uint16) (PG_VERSION_NUM / 10000)};
#if PG_VERSION_NUM < 180000
	c.json_null_cast_raises = true;
#else
	c.rowcompare_index_quals = c.tracks_disabled_nodes = c.supports_not_enforced = c.supports_explain_sift = true;
#endif
#if PG_VERSION_NUM < 190000
	c.supports_semi_unique_path = true;
#endif
	return c;
}
SiftRsPgCostParams sift_pg_cost_params(void) {
	return (SiftRsPgCostParams) {
		.seq_page_cost = seq_page_cost, .random_page_cost = random_page_cost, .cpu_tuple_cost = cpu_tuple_cost,
		.cpu_index_tuple_cost = cpu_index_tuple_cost, .cpu_operator_cost = cpu_operator_cost,
		.parallel_setup_cost = parallel_setup_cost, .parallel_tuple_cost = parallel_tuple_cost,
		.work_mem_bytes = (uint64) Max(work_mem, 64) * 1024ULL, .hash_mem_multiplier = hash_mem_multiplier,
		.effective_cache_pages = (double) effective_cache_size, .shared_buffers_pages = (double) NBuffers,
		.max_parallel_workers_per_gather = max_parallel_workers_per_gather, .granule_rows = (uint32) sift_f2_granule_rows(),
		.enable_hashagg = enable_hashagg, .enable_hashjoin = enable_hashjoin, .enable_nestloop = enable_nestloop,
		.enable_indexscan = enable_indexscan, .enable_seqscan = enable_seqscan,
	};
}
SiftRsPlannerConfig sift_pg_planner_config(void) {
	return (SiftRsPlannerConfig) {
		.enable_agg = sift_enable_agg, .enable_scope = sift_agg_scope, .enable_star = sift_enable_agg,
		.enable_unnest = sift_enable_agg, .enable_hybrid = sift_enable_agg, .enable_fuse = sift_enable_agg,
		.enable_cte_rewrite = sift_enable_agg, .enable_adaptive_keys = sift_enable_agg, .force_agg = sift_agg_force,
	};
}
int32 sift_pg_path_disabled_nodes(const Path *p) {
#if PG_VERSION_NUM >= 180000
	return p != NULL ? p->disabled_nodes : 0;
#else
	return p != NULL && sift_path_disabled(p) ? 1 : 0;
#endif
}
void sift_pg_path_set_disabled_nodes(Path *p, int32 n) {
#if PG_VERSION_NUM >= 180000
	if (p != NULL)
		p->disabled_nodes = n;
#else
	(void) p;
	(void) n;
#endif
}
bool sift_pg_constraint_enforced(Form_pg_constraint con) {
#if PG_VERSION_NUM >= 180000
	return con != NULL && con->conenforced;
#else
	return con != NULL;
#endif
}
Node *sift_pg_append_part_prune(const PlannedStmt *stmt, const Plan *plan) {
#if PG_VERSION_NUM >= 180000
	if (plan != NULL && stmt != NULL && IsA(plan, Append) && SIFT_APPEND_HAS_PART_PRUNE((const Append *) plan))
		return (Node *) list_nth(stmt->partPruneInfos, ((const Append *) plan)->part_prune_index);
	if (plan != NULL && stmt != NULL && IsA(plan, MergeAppend) && SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *) plan))
		return (Node *) list_nth(stmt->partPruneInfos, ((const MergeAppend *) plan)->part_prune_index);
#else
	(void) stmt;
	if (plan != NULL && IsA(plan, Append))
		return (Node *) ((const Append *) plan)->part_prune_info;
	if (plan != NULL && IsA(plan, MergeAppend))
		return (Node *) ((const MergeAppend *) plan)->part_prune_info;
#endif
	return NULL;
}
ScanKeyData sift_agg_json_length_key(const List *q) {
	return (ScanKeyData) {.sk_attno = intVal(lsecond(q)), .sk_strategy = COL_STRAT_JSONB_LENGTH, .sk_argument = Int64GetDatum(COL_JSON_LENGTH_ARG(intVal(lthird(q)), intVal(lfourth(q)), intVal(list_nth(q, 4))))};
}
static Node *plan_length_vars_cb(Node *n, void *ctx) {
	return (Node *) sift_rs_plan_length_vars_node(n, ctx);
}
static bool plan_grain_walker_cb(Node *n, void *ctx) {
	return sift_rs_plan_grain_walker_node(n, ctx);
}
static bool plan_distinct_walker_cb(Node *n, void *ctx) {
	return sift_rs_plan_distinct_walker_node(n, ctx);
}
static bool plan_fuse_deps_cb(PlanState *ps, void *ctx) {
	return sift_rs_plan_fuse_visit_deps_node(ps, ctx);
}
static void plan_fuse_reg_gone_cb(void *arg) {
	sift_rs_plan_fuse_reg_gone(((FuseRegSlot *) arg)->estate);
}
static void plan_jpar_guard_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_rs_plan_jpar_guard_exit();
}
static PlannedStmt *agg_planner(SIFT_PLANNER_PARAMS) {
	const bool	col_plan = sift_col_plan_begin();
	const bool	probing = sift_cte_probe_once_open();
	PlanHookCtx pctx = {SIFT_PLANNER_SAVE};
	PlannedStmt *stmt;
	PG_TRY(); {
		if (col_plan)
			agg_refusals_begin();
		stmt = (PlannedStmt *) sift_rs_plan_statement(parse, &pctx);
		if (cte_runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	} PG_FINALLY(); {
		sift_col_plan_end(col_plan);
		sift_cte_probe_once_end(probing);
	} PG_END_TRY();
	return stmt;
}
void sift_agg_cte_init(void) {
	RegisterCustomScanMethods(&sift_agg_batch_agg_plan_methods);
	cte_prev_planner_hook = planner_hook;
	planner_hook = agg_planner;
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_star_dict_hash_bytes);
PGDLLEXPORT Datum sift_test_star_dict_hash_bytes(PG_FUNCTION_ARGS) {
	PG_RETURN_INT64((int64) sift_rs_star_dict_hash_bytes(PG_GETARG_BOOL(0)));
}
#endif

/* ---- Flat PG leaf helpers (called only inside sift_plan_leaf_op's SIFT_HOST_TRY) ---- */
static void
leaf_agg2_op(uint32 op, SiftPmLeafArgs *a) {
	int64		s = a->i[0];
	if (op == 1)
		a->u[0] = s == 0 ? sift_hybrid_b_chunk(a->p[0], (SiftHybridHitFn) a->p[1], a->p[2], a->u[0] != 0) :
			s == 1 ? sift_hybrid_b_chunk_pages(a->p[0], (SiftHybridPageFn) a->p[1], a->p[2]) :
			s == 2 ? ((SiftAsofNext) a->p[0]) (a->p[1], a->p[2]) :
			s == 3 ? sift_star_lazy_probe(a->p[0], a->p[1], a->p[2]) :
			s == 4 ? sift_agg_star_fit_raw_push(a->p[0], a->p[1], (int) a->i[1], *(const SiftStarPush *) a->p[2], a->p[3]) :
			s == 5 ? sift_agg_star_fit_push(a->p[0], a->p[1], (int) a->i[1], a->p[2]) :
			s == 6 ? sift_spill_get(a->p[0], (uint32) a->u[0], a->p[1], a->p[2], a->p[3], a->p[4]) :
			s == 7 ? sift_gj_bits_get(a->p[0], a->u[0]) :
			s == 8 ? ((SiftJoinMatchFn) a->p[0]) (a->p[1], a->p[2]) :
			(uint64) (uintptr_t) (s == 9 ? (void *) sift_spill_create(a->p[0], (uint32) a->u[0]) : s == 10 ? (void *) sift_gj_bits_open(a->p[0]) : s == 11 ? (void *) sift_rs_own(a->p[0], a->p[1], (void (*) (void *)) a->p[3]) : s == 12 ? (void *) sift_mem_allocset_create(a->p[0], a->p[2]) : s == 13 ? (void *) MemoryContextSwitchTo(a->p[0]) : s == 14 ? (void *) list_make1(makeString(pstrdup(a->p[0]))) : s == 15 ? (void *) expression_tree_mutator(a->p[0], plan_length_vars_cb, a->p[2]) : s == 16 ? (void *) lappend(a->p[0], makeString(pstrdup(a->p[1]))) : (void *) makeVar((Index) a->u[0], (AttrNumber) a->i[1], (Oid) a->u[1], -1, InvalidOid, 0));
	else if (op == 2) {
		if (s == 0)
			sift_hybrid_b_emit(a->p[0], (SiftHybridSink) a->p[1], a->p[2]);
		else if (s == 1)
			((SiftAsofRetain) a->p[0]) (a->p[1], a->u[0]);
		else if (s == 2)
			sift_star_lazy_close(a->p[0]);
		else if (s == 3)
			sift_spill_put(a->p[0], (uint32) a->u[0], a->u[1], a->p[1], (uint32) a->u[2]);
		else if (s == 4)
			sift_spill_rewind(a->p[0], (uint32) a->u[0]);
		else if (s == 5)
			sift_spill_drop(a->p[0], (uint32) a->u[0]);
		else if (s == 6)
			sift_spill_free(a->p[0]);
		else if (s == 7)
			sift_gj_bits_set(a->p[0], a->u[0]);
		else if (s == 8)
			sift_gj_bits_close(a->p[0]);
		else if (s == 9)
			((SiftStarUnmatchedFn) a->p[0]) (a->p[1], (int) a->i[1], a->p[2]);
		else if (s == 10)
			list_free(a->p[0]);
		else {
			sift_agg_unnest_array_rte(a->p[0], a->p[1]);
			a->u[0] = exprType(a->p[0]);
			a->i[1] = ((const RangeTblFunction *) a->p[2])->funccolcount;
		}
	} else if (op == 3) {
		const SiftVec *v = a->p[0];
		Datum		d = a->u[1] != 0 ? sift_agg_numeric_nan() : (v->type == SVEC_DATUM ? ((const Datum *) v->data)[a->u[0]] : sift_agg_native_datum(v, (uint16) a->u[0], NUMERICOID, v->scale));
		bytea	   *w = sift_distinct_numeric_wire(d);
		a->p[1] = w;
		a->p[2] = VARDATA(w);
		a->u[2] = VARSIZE(w) - VARHDRSZ;
	} else if (op == 4) {
		int			ovf = 0;
		DateADT		d = (DateADT) a->i[0];
		int64		tz = a->u[0] == 0 ? (date2j((int) a->i[0], 1, 1) - POSTGRES_EPOCH_JDATE) : a->u[0] == 1 ? sift_date_to_ts(d, &ovf) : sift_date_to_tz(d, &ovf);
		a->i[1] = tz;
		a->i[2] = ovf;
		if (a->u[0] == 3)
			a->u[0] = (ovf == 0 && !TIMESTAMP_NOT_FINITE(tz) && tz > MIN_TIMESTAMP + USECS_PER_DAY && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz))) == d && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz - 1))) < d);
	} else if (op == 5) {
		Interval	step = {.time = a->i[3], .day = (int32) a->i[2], .month = (int32) a->i[1]};
		if (a->u[3] == 0)
			a->i[1] = a->u[0] == F_DATE_TRUNC_TEXT_TIMESTAMP ? DatumGetTimestamp(DirectFunctionCall2(timestamp_trunc, (Datum) a->u[1], TimestampGetDatum(a->i[0]))) : a->u[0] == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? DatumGetTimestampTz(DirectFunctionCall2(timestamptz_trunc, (Datum) a->u[1], TimestampTzGetDatum(a->i[0]))) : DatumGetTimestampTz(DirectFunctionCall3(timestamptz_trunc_zone, (Datum) a->u[1], TimestampTzGetDatum(a->i[0]), (Datum) a->u[2]));
		else
			a->i[0] = a->u[0] == F_DATE_TRUNC_TEXT_TIMESTAMP ? DatumGetTimestamp(DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(a->i[0]), IntervalPGetDatum(&step))) : a->u[0] == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? DatumGetTimestampTz(DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(a->i[0]), IntervalPGetDatum(&step))) : DatumGetTimestampTz(DirectFunctionCall3(timestamptz_pl_interval_at_zone, TimestampTzGetDatum(a->i[0]), IntervalPGetDatum(&step), (Datum) a->u[1]));
	} else if (op == 6)
		a->u[0] = s == 0 ? get_opcode((Oid) a->u[0]) : s == 1 ? get_commutator((Oid) a->u[0]) : s == 2 ? get_negator((Oid) a->u[0]) : s == 3 ? lookup_type_cache((Oid) a->u[0], TYPECACHE_BTREE_OPFAMILY)->btree_opf : s == 4 ? (uint64) get_op_opfamily_strategy((Oid) a->u[0], (Oid) a->u[1]) : s == 5 ? (uint64) exprType(a->p[0]) : s == 6 ? (uint64) (uintptr_t) lookup_type_cache((Oid) a->u[0], TYPECACHE_RANGE_INFO) : s == 7 ? WaitEventExtensionNew("SiftJoinParBarrier") : s == 8 ? (uint64) sift_limit(star_join_parts, STAR_MAX_PARTS) : s == 9 ? (uint64) get_element_type(exprType(a->p[0])) : s == 10 ? (uint64) (OidIsValid((Oid) a->u[0]) && get_collation_isdeterministic((Oid) a->u[0])) : s == 11 ? (uint64) (func_volatile((Oid) a->u[0]) == PROVOLATILE_IMMUTABLE && func_strict((Oid) a->u[0])) : s == 12 ? (uint64) (uintptr_t) ((contain_volatile_functions(a->p[0]) || contain_subplans(a->p[0]) || agg_node_may_raise(a->p[0]) || exprType(a->p[0]) != BOOLOID) ? NIL : pull_var_clause(a->p[0], PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)) : s == 13 ? (uint64) (uintptr_t) DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) a->u[0])) : (uint64) (uintptr_t) TextDatumGetCString((Datum) a->u[0]);
	else if (op == 7) {
		if (s == 0) {
			char	   *str = TextDatumGetCString((Datum) a->u[0]);
			a->p[0] = downcase_truncate_identifier(str, strlen(str), false);
		} else if (s == 1) {
			const Interval *iv = DatumGetIntervalP((Datum) a->u[0]);
			a->u[1] = !INTERVAL_NOT_FINITE(iv);
			a->i[1] = iv->month;
			a->i[2] = iv->day;
			a->i[3] = iv->time;
		} else if (s == 2) {
			int			strat = (int) a->i[1];
			int64		k = 0;
			a->i[2] = xtime_bound((Oid) a->u[0], (Oid) a->u[1], (Datum) a->u[2], &strat, &k);
			a->i[1] = strat;
			a->i[3] = k;
		} else {
			double		v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, (Datum) a->u[0]));
			a->u[1] = f64_u64(v);
			a->u[0] = isfinite(v) && DatumGetBool(DirectFunctionCall2(numeric_eq, (Datum) a->u[0], DirectFunctionCall1(float8_numeric, Float8GetDatum(v))));
		}
	} else if (op == 8) {
		SiftJoinParDsm *dsm = a->p[0];
		bool		ok = a->u[0] != 0;
		if (s == 0)
			BarrierInit(&dsm->build_barrier, 0);
		else if (s == 1)
			a->i[1] = BarrierAttach(&dsm->build_barrier);
		else if (s == 2)
			BarrierDetach(&dsm->build_barrier);
		else if (s == 3)
			BarrierArriveAndWait(&dsm->build_barrier, (uint32) a->u[0]);
		else if (s == 4)
			sift_shm_register_before_exit(plan_jpar_guard_exit_cb, 0);
		else {
			((SiftJparBuildFn) a->p[0]) (a->p[1], ok, &ok);
			a->u[1] = ok;
		}
	} else if (op == 9) {
		Datum		v = (Datum) a->u[0];
		bool		isnull = false;
		if (s == 0) {
			bool		nat = sift_agg_type_native((Oid) a->u[0]);
			a->u[1] = nat;
			a->u[2] = !nat && get_typbyval((Oid) a->u[0]);
			a->u[3] = (uint32) sift_agg_class((Oid) a->u[0]);
			a->i[1] = nat ? 0 : get_typlen((Oid) a->u[0]);
		} else if (s == 1) {
			bytea	   *w = sift_distinct_numeric_wire(v);
			a->p[1] = VARDATA(w);
			a->u[1] = VARSIZE(w) - VARHDRSZ;
		} else if (s == 2) {
			struct varlena *t = pg_detoast_datum((struct varlena *) DatumGetPointer(v));
			a->p[1] = t;
			a->u[1] = VARSIZE(t);
		} else if (s == 3) {
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));
			a->p[1] = VARDATA_ANY(t);
			a->u[1] = VARSIZE_ANY_EXHDR(t);
			a->p[2] = (Pointer) t != DatumGetPointer(v) ? t : NULL;
		} else if (s == 4)
			a->i[1] = sift_int_key((Oid) a->u[1], v);
		else if (s == 5)
			a->p[1] = DatumGetUUIDP(v)->data;
		else if (s == 6) {
			a->u[0] = (uint64) slot_getattr(a->p[0], (int) a->i[1], &isnull);
			a->u[1] = isnull;
		} else {
			RangeBound	lo, hi;
			range_deserialize(a->p[0], DatumGetRangeTypeP(v), &lo, &hi, &isnull);
			a->u[2] = (isnull ? 1U : 0U) | (lo.infinite ? 2U : 0U) | (lo.inclusive ? 4U : 0U) | (hi.infinite ? 8U : 0U) | (hi.inclusive ? 16U : 0U);
			a->i[1] = lo.infinite ? 0 : sift_int_key((Oid) a->u[1], lo.val);
			a->i[2] = hi.infinite ? 0 : sift_int_key((Oid) a->u[1], hi.val);
		}
	} else if (op == 10) {
		if (s == 0) {
			Oid			t = (Oid) a->u[0], c = (Oid) a->u[1];
			bool		dom = getBaseType(t) != t;
			a->u[2] = (dom ? 1U : 0U) | ((!sift_conn_integer_type(t) && t != BPCHAROID && !dom && !sift_keymap_type(t) && strcmp(format_type_be(t), "citext") == 0) ? 2U : 0U) | ((t != UUIDOID && sift_keymap_type(t) && OidIsValid(c) && !get_collation_isdeterministic(c)) ? 4U : 0U);
		} else if (s == 1)
			ScanKeyEntryInitialize(a->p[0], 0, (AttrNumber) a->i[1], BTEqualStrategyNumber, InvalidOid, (Oid) a->u[0], (RegProcedure) a->u[1], (Datum) a->u[2]);
		else if (s == 2 || s == 7 || s == 10 || s == 11)
			a->u[0] = s == 2 ? (uintptr_t) sift_keystore_open((Oid) a->u[0], (LOCKMODE) a->i[1]) : s == 7 ? (uint64) sift_keystore_find_code(a->p[0], a->p[1], (uint32) a->u[0]) : s == 10 ? (uintptr_t) sift_keystore_need(a->p[0], a->p[1], (AttrNumber) a->i[1]) : (uintptr_t) sift_scope_specs(a->p[0]);
		else if (s == 3)
			sift_keystore_close(a->p[0]);
		else if (s == 4) {
			Relation	rel = a->p[0];
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) a->i[1] - 1);
			a->u[1] = att->atttypid;
			a->u[2] = att->attcollation;
			a->p[1] = NameStr(att->attname);
			a->p[2] = RelationGetRelationName(rel);
			a->u[0] = a->u[3] != 0 ? sift_keystore_find(rel, (AttrNumber) a->i[1]) : InvalidOid;
		} else if (s == 5)
			sift_keystore_refresh(a->p[0]);
		else if (s == 6)
			(void) sift_keystore_intern(a->p[0], a->p[1], a->p[2], a->p[3]);
		else if (s == 8) {
			uint32		len = 0;
			a->p[1] = (void *) sift_keystore_string(a->p[0], (uint32) a->u[0], &len);
			a->u[1] = len;
		} else if (s == 9) {
			if ((Oid) a->u[0] == UUIDOID) {
				if (a->u[1] != UUID_LEN)
					SIFT_DAMAGE_OTHER_DATA(errmsg("the scope key store of a uuid column holds code %lld of %u bytes", (long long) a->i[1], (uint32) a->u[1]));
				pg_uuid_t  *u = palloc(UUID_LEN);
				memcpy(u->data, a->p[0], UUID_LEN);
				a->u[2] = (uint64) UUIDPGetDatum(u);
			} else
				a->u[2] = (uint64) PointerGetDatum(cstring_to_text_with_len(a->p[0], (int) a->u[1]));
		} else if (s == 12) {
			Relation	r = NULL;
			AttrNumber	m = 0, k = 0;
			sift_scope_relation(a->p[0], a->p[1], ((SiftScopeSpecs *) a->p[2])->s[a->i[1]], &r, &m, &k);
			a->p[3] = r;
			a->i[2] = m;
			a->i[3] = k;
		} else if (s == 13)
			sift_keystore_ensure_all(a->p[0], a->p[1]);
		else if (s == 14)
			table_close(a->p[0], NoLock);
		else
			list_free_deep(a->p[0]);
	}
}

static void
leaf_emit_fuse_op(uint32 op, SiftPmLeafArgs *a) {
	int64		s = a->i[0];
	if (op == 20) {
		if (s <= 10)
			a->u[0] = s == 0 ? (uintptr_t) cte_plan_query(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1])) :
				s == 1 ? (uintptr_t) cte_prepare_cte_variant(a->p[0], a->p[1], a->p[2], a->u[0] != 0, a->u[1] != 0, a->p[3], (MemoryContext *) &a->p[5]) :
				s == 2 ? (uintptr_t) cte_plan_dimension_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1]), a->p[2], a->p[3], a->u[0] != 0, a->p[4], a->p[5], a->p[7], a->p[8]) :
				s == 3 ? (uintptr_t) cte_plan_union_buckets_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1]), a->p[3]) :
				s == 4 ? (uintptr_t) cte_plan_plain_in(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1]), a->p[2], a->p[3], a->p[4], a->p[6], a->u[0] != 0, a->u[1] != 0) :
				s == 5 ? (uintptr_t) cte_plan_cte_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1]), a->p[2], a->p[3], a->p[4], a->p[5], a->p[6], a->p[8], a->p[9], (Query *) (uintptr_t) a->u[0]) :
				s == 6 ? (uintptr_t) cte_plan_lateral_share_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) a->p[0], (Query *) a->p[1]), a->p[2], a->p[3], a->p[4], a->p[5], a->p[6], a->p[7], a->p[9], (const PlannedStmt *) (uintptr_t) a->u[0]) :
				s == 7 ? (uintptr_t) sift_cte_scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead)) :
				s == 8 ? (uintptr_t) sift_cte_mark_join_origins(a->p[0]) :
				s == 9 ? (uintptr_t) copyObject(a->p[0]) :
				sift_agg_prune_grouping_sets(a->p[0]);
		else if (s == 11)
			sift_agg_normalize_or_membership(a->p[0]);
		else if (s == 12)
			sift_json_build_object_swap(a->p[0]);
		else if (s == 13)
			sift_cte_discover_scans(a->p[0], a->p[1]);
		else if (s == 14)
			hash_destroy(a->p[0]);
		else if (s == 15)
			sift_agg_drop_unused_laterals(a->p[0]);
		else if (s == 16)
			sift_agg_plain_grouping_sets(a->p[0]);
		else if (s == 17)
			sift_cte_restore_join_origins(a->p[0], a->p[1]);
		else
			SIFT_PLAN_COUNT(lateral_copies);
	} else if (op == 21) {
		const AggPlan *p = a->p[0];
		if (s == 0)
			a->i[1] = sift_agg_top_attno_of(p->root, a->p[1], p->rel->relid, (AttrNumber) a->i[1]);
		else if (s == 1) {
			RelOptInfo *leaf = a->p[1];
			int			k = (int) a->i[1], kind = (int) a->i[2];
			double		groups = u64_f64(a->u[0]);
			SiftRsPartLeafPrice *out = a->p[2];
			SiftAggSpec spec = *sift_agg_spec_of_source(&p->spec, k), alone = spec;
			SiftAggRelSource src = {.reloid = sift_agg_spec_part_oid(&p->spec, k), .is_table = sift_agg_spec_part_is_table(&p->spec, k)};
			bool		walks = false;
			foreach_ptr(IndexOptInfo, ix, leaf->indexlist)
				if (ix->indexoid == src.reloid)
					src.ix = ix;
			spec.relid = src.reloid;
			spec.is_table = src.is_table;
			alone.nparts = 0;
			if (kind == 0) {
				SiftAggAggPrice pr = src.is_table ? (SiftAggAggPrice) {0} : sift_agg_agg_price(p->root, leaf, src.ix, &spec);
				if (src.is_table)
					sift_agg_table_spec_cost(p->root, leaf, src.reloid, &spec, groups, &out->open, &out->run);
				else
					sift_agg_price_cost(&pr, groups, &out->open, &out->run);
				out->fixed = src.is_table ? sift_agg_open_cost(p->root, leaf, &spec, src.reloid, true) : pr.open;
				out->emit = Max(groups, 1.0) * cpu_tuple_cost;
				out->alone = sift_agg_open_cost(p->root, leaf, &alone, src.reloid, src.is_table);
				out->rows = leaf->rows;
			} else {
				if (kind == 1 || src.is_table)
					sift_agg_rows_source_scan_price(p->root, leaf, &src, &spec, &out->open, &out->run);
				out->rows = (kind == 1 || src.is_table) ? leaf->rows : sift_agg_rows_index_price(p->root, leaf, src.ix, &spec, &out->open, &out->run, &walks);
				out->fixed = out->open;
				out->emit = 0.0;
				out->alone = SIFT_OPEN_OPS * cpu_operator_cost;
			}
			out->tuples = Max(leaf->tuples, 0.0);
		} else if (s == 2 || s == 4 || s == 7)
			a->u[0] = s == 2 ? f64_u64(sift_agg_part_prune_start_share(p->root, &p->spec, (int) a->i[1])) : s == 4 ? f64_u64(sift_agg_scope_plan_route_share(p, u64_f64(a->u[0]))) : f64_u64(sift_strip_disable_cost(sift_agg_dim_cost(NULL, a->p[0], NULL)));
		else if (s == 3) {
			AggPlan    *mp = a->p[0];
			if (mp->scan == NULL)
				mp->scan = palloc0(sizeof(SiftAggAggPrice));
			if (a->u[0] != 0)
				*(SiftAggAggPrice *) mp->scan = sift_agg_agg_price(mp->root, mp->rel, mp->index, &mp->spec);
			a->p[1] = (void *) mp->scan;
		} else if (s == 5) {
			SiftAggRelSource src = {.reloid = p->relid, .is_table = p->is_table, .ix = p->index};
			Cost		c0 = 0.0, c1 = 0.0;
			if (a->u[2] == 0)
				sift_agg_rows_source_scan_price(p->root, p->rel, &src, &p->spec, &c0, &c1);
			else if (!p->is_table)
				sift_agg_price_cost(sift_agg_plan_bound_scan(a->p[0]), u64_f64(a->u[0]), &c0, &c1);
			else
				sift_agg_table_spec_cost(p->root, p->rel, p->relid, &p->spec, u64_f64(a->u[0]), &c0, &c1);
			a->u[0] = f64_u64(c0);
			a->u[1] = f64_u64(c1);
		} else {
			double		touch = 1.0;
			a->u[1] = f64_u64(sift_agg_text_cost(p->root, p->rel, p->text, p->text_quals, p->text_queries, &touch));
			a->u[0] = f64_u64(touch);
		}
	} else if (op == 22) {
		if (s == 0) {
			const TargetEntry *tle = get_tle_by_resno(((const Plan *) a->p[0])->targetlist, (AttrNumber) a->i[1]);
			int16		len = 0;
			bool		byval = false;
			a->u[0] = 0;
			if (tle != NULL) {
				get_typlenbyval(exprType((Node *) tle->expr), &len, &byval);
				a->u[0] = !(len == -2 || (byval && (len < 1 || len > (int16) sizeof(Datum))));
			}
		} else if (s == 1) {
			SortSupportData ssup = {.ssup_cxt = CurrentMemoryContext, .ssup_collation = (Oid) a->u[1]};
			PrepareSortSupportFromOrderingOp((Oid) a->u[0], &ssup);
			a->u[2] = (ssup.comparator == ssup_datum_signed_cmp || ssup.comparator == ssup_datum_int32_cmp || ssup.comparator == ssup_datum_unsigned_cmp);
		} else {
			Sort	   *srt = a->p[0];
			Plan	   *child = srt->plan.lefttree;
			CustomScan *cs = makeNode(CustomScan);
			List	   *att = NIL, *op_l = NIL, *coll = NIL, *nf = NIL;
			int			resno = 1;
			for (int i = 0; i < srt->numCols; i++) {
				att = lappend_int(att, srt->sortColIdx[i]);
				op_l = lappend_oid(op_l, srt->sortOperators[i]);
				coll = lappend_oid(coll, srt->collations[i]);
				nf = lappend_int(nf, srt->nullsFirst[i]);
			}
			cs->scan.plan = (Plan) {.type = T_CustomScan, .startup_cost = srt->plan.startup_cost, .total_cost = srt->plan.total_cost, .plan_rows = srt->plan.plan_rows, .plan_width = srt->plan.plan_width, .parallel_safe = srt->plan.parallel_safe, .plan_node_id = srt->plan.plan_node_id, .initPlan = srt->plan.initPlan, .extParam = srt->plan.extParam, .allParam = srt->plan.allParam, .lefttree = child};
			cs->flags = CUSTOMPATH_SUPPORT_BACKWARD_SCAN | CUSTOMPATH_SUPPORT_MARK_RESTORE;
			foreach_node(TargetEntry, ctle, child->targetlist) {
				const Node *e = (Node *) ctle->expr;
				const TargetEntry *tle = get_tle_by_resno(srt->plan.targetlist, resno);
				TargetEntry *t = makeTargetEntry((Expr *) makeVar(INDEX_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, (tle ? tle : ctle)->resname, (tle ? tle : ctle)->resjunk);
				t->ressortgroupref = (tle ? tle : ctle)->ressortgroupref;
				cs->scan.plan.targetlist = lappend(cs->scan.plan.targetlist, t);
				cs->custom_scan_tlist = lappend(cs->custom_scan_tlist, makeTargetEntry((Expr *) makeVar(OUTER_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, (tle ? tle : ctle)->resname, (tle ? tle : ctle)->resjunk));
				resno++;
			}
			cs->custom_private = list_make4(att, op_l, coll, nf);
			cs->methods = &sift_agg_rank_plan_methods;
			a->p[1] = &cs->scan.plan;
		}
	} else if (op == 23) {
		if (s <= 9)
			a->u[0] = s == 0 ? expression_tree_walker(a->p[0], plan_grain_walker_cb, a->p[1]) : s == 1 ? expression_tree_walker(a->p[0], plan_distinct_walker_cb, a->p[1]) : s == 2 ? query_tree_walker(a->p[0], plan_distinct_walker_cb, a->p[1], QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES) : s == 3 ? contain_volatile_functions(a->p[0]) : s == 4 ? (check_stack_depth(), planstate_tree_walker(a->p[0], plan_fuse_deps_cb, a->p[1])) : s == 5 ? DatumGetUInt64(hash_any_extended((const unsigned char *) &a->u[0], 2 * sizeof(uint64), a->u[3])) : s == 6 ? (uintptr_t) sift_agg_group_exprs_of(((AggPlan *) a->p[0])->root) : s == 7 ? sift_agg_plan_table(a->p[0], ((AggPlan *) a->p[0])->relid) : s == 8 ? sift_agg_compile_on(a->p[0], a->p[1], a->p[2]) : sift_agg_plan_shape(a->p[0], a->p[1], a->p[2]);
		else if (s == 10)
			sift_agg_plan_index(a->p[0], a->p[1]);
		else if (s == 11) {
			PlannerInfo *root = a->p[0];
			RelOptInfo *fact = a->p[1];
			IndexOptInfo *ix = a->p[3];
			Oid			relid = ix != NULL ? ix->indexoid : planner_rt_fetch(fact->relid, root)->relid;
			AggPlan		p = {.root = root, .rel = fact, .out = a->p[2], .relid = relid, .index = ix};
			Relation	rel = sift_agg_source_open(relid, ix == NULL, AccessShareLock, NULL);
			a->u[0] = sift_agg_compile_fact_source(&p, a->p[4], rel);
			sift_agg_source_close(rel, ix == NULL, NoLock);
			*(SiftAggSpec *) a->p[5] = p.spec;
			*(List **) a->p[6] = p.scan_tlist;
		} else if (s == 12)
			sift_agg_stage_target(a->p[0], UPPERREL_DISTINCT, a->p[1]);
		else if (s == 13)
			a->p[2] = lappend(a->p[2], get_sortgroupclause_expr(a->p[0], a->p[1]));
		else if (s == 14)
			sift_agg_lookup_paths(a->p[0], a->p[1], a->p[2], NULL, a->p[3]);
		else if (s == 15)
			sift_agg_partition_paths(a->p[0], a->p[1], a->p[2], NULL, a->p[3]);
		else
			sift_agg_scan_paths(a->p[0], a->p[1], a->p[2], NULL, a->p[3]);
	} else if (op == 24) {
		if (s == 0) {
			EState	   *es = a->p[0];
			FuseRegSlot *sl = MemoryContextAllocZero(es->es_query_cxt, sizeof(FuseRegSlot));
			sl->estate = es;
			sl->cb = (MemoryContextCallback) {.func = plan_fuse_reg_gone_cb, .arg = sl};
			MemoryContextRegisterResetCallback(es->es_query_cxt, &sl->cb);
			a->p[1] = &sl->reg;
		} else if (s == 1) {
			MemoryContext old = MemoryContextSwitchTo(((EState *) a->p[0])->es_query_cxt);
			((SiftAggFuseReg *) a->p[1])->arms = lappend(((SiftAggFuseReg *) a->p[1])->arms, a->p[2]);
			MemoryContextSwitchTo(old);
		} else if (s <= 8)
			a->u[0] = s == 2 ? equal(a->p[0], a->p[1]) : s == 3 ? (((const SiftAggFuseArm *) a->p[0])->may_union == NULL || ((const SiftAggFuseArm *) a->p[0])->may_union(a->p[0], a->p[1])) : s == 4 ? sift_agg_fuse_gates_fit(a->p[0]) : s == 5 ? ((const SiftAggFuseOps *) a->p[0])->arm_mask(a->p[1], (int) a->i[1], a->p[2], a->p[3]) : s == 6 ? (uintptr_t) index_open((Oid) a->u[0], AccessShareLock) : s == 7 ? (uintptr_t) psprintf("%s (%s)", RelationGetRelationName((Relation) a->p[0]), (const char *) a->p[2]) : (uintptr_t) deparse_expression(a->p[0], set_deparse_context_plan(((ExplainState *) a->p[1])->deparse_cxt, ((PlanState *) a->p[2])->plan, a->p[4]), ((ExplainState *) a->p[1])->verbose, false);
		else if (s == 9)
			((const SiftAggFuseOps *) a->p[0])->consume(a->p[1], (int) a->i[1], a->p[2], (uint16) a->u[0]);
		else if (s == 10)
			ExplainPropertyText(a->p[0], a->p[1], a->p[2]);
		else if (s == 11)
			ExplainPropertyInteger(a->p[0], NULL, a->i[1], a->p[2]);
		else if (s == 12)
			ExplainPropertyUInteger(a->p[0], NULL, a->u[0], a->p[2]);
		else if (s == 13)
			sift_agg_explain_heap_checks(a->p[0], a->u[0], a->u[1], a->p[1]);
		else
			index_close(a->p[0], NoLock);
	} else if (op == 25) {
		if (s == 0) {
			a->i[1] = agg_op_strategy((Oid) a->u[0], exprType(a->p[0]));
			a->u[1] = sift_agg_scope_runtime_stable_expr(a->p[1]);
		} else if (s == 1) {
			SiftScopeLayoutDimKind k = 0;
			a->i[1] = sift_agg_scope_scalar_dim(a->p[0], a->p[1], &k);
			a->u[0] = (uint32) k;
		} else if (s == 2) {
			ScopePlan  *p = a->p[0];
			p->dim_set_exprs = lappend(p->dim_set_exprs, a->p[1]);
			a->u[0] = sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = (int) a->i[1], .op = SDFLT_IN_SET, .neg = a->u[1] != 0, .ival = list_length(p->dim_set_exprs) - 1, .funcid = (Oid) a->u[2], .collid = (Oid) a->u[3]});
		} else if (s == 3) {
			const Const *c = a->p[0];
			Oid			elem = get_element_type(c->consttype);
			a->u[0] = elem;
			if (!c->constisnull && OidIsValid(elem)) {
				int			n = 0;
				int16		tl = 0;
				bool		bv = false;
				char		al = 0;
				get_typlenbyvalalign(elem, &tl, &bv, &al);
				deconstruct_array(DatumGetArrayTypeP(c->constvalue), elem, tl, bv, al, (Datum **) &a->p[1], (bool **) &a->p[2], &n);
				a->i[1] = n;
				a->i[2] = tl;
				a->u[1] = bv;
			}
		} else if (s == 4)
			a->u[0] = datumIsEqual((Datum) a->u[0], (Datum) a->u[1], a->u[2] != 0, (int16) a->i[1]);
		else if (s == 5) {
			List	   *path = NIL;
			const Var  *doc = sift_agg_doc_chain(a->p[0], &path);
			int			att = 0;
			a->u[0] = doc != NULL && list_length(path) <= 1 && sift_agg_json_doc_att(a->p[1], (const Expr *) doc, &att);
			a->i[1] = att;
			a->p[2] = path != NIL ? strVal(linitial(path)) : NULL;
		} else if (s == 6)
			a->p[0] = list_make5(makeInteger(JQ_LENGTH), makeInteger((int) a->i[1]), makeInteger((int) a->i[2]), makeInteger((int) a->i[3]), makeInteger((int) a->u[0]));
		else if (s == 7) {
			const Jsonb *jb = memcpy(MemoryContextAlloc(a->p[1], a->u[0]), a->p[0], a->u[0]);
			a->i[1] = JB_ROOT_COUNT(jb);
			a->u[1] = JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb);
		} else
			(void) DirectFunctionCall1(jsonb_array_length, PointerGetDatum(memcpy(MemoryContextAlloc(a->p[1], a->u[0]), a->p[0], a->u[0])));
	}
}

SiftStatus
sift_plan_leaf_op(uint32 op, SiftPmLeafArgs *a, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st);
	{
		if (op < 20)
			leaf_agg2_op(op, a);
		else
			leaf_emit_fuse_op(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Infallible PG struct-field / AST / macro reader ---- */
uint64
sift_plan_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0) {
	uint64	   *o = (uint64 *) p1;
	if (op == 1)
		return i0 == 0 ? (uintptr_t) CurrentMemoryContext : i0 == 1 ? (uintptr_t) ((const RelabelType *) p0)->arg : i0 == 2 ? (uintptr_t) ((const RestrictInfo *) p0)->clause : i0 == 3 ? (uintptr_t) strVal(unconstify(void *, p0)) : i0 == 4 ? (uintptr_t) ((const EState *) p0)->es_query_cxt : i0 == 5 ? (uint64) (IsA(p0, Var) ? 1 : IsA(p0, Const) ? 2 : IsA(p0, FuncExpr) ? 3 : IsA(p0, OpExpr) ? 4 : IsA(p0, RelabelType) ? 5 : IsA(p0, Param) ? 6 : IsA(p0, NullTest) ? 7 : IsA(p0, BoolExpr) ? 8 : IsA(p0, Aggref) ? 9 : IsA(p0, RestrictInfo) ? 10 : IsA(p0, Query) ? 11 : IsA(p0, SubLink) ? 12 : IsA(p0, JoinExpr) ? 13 : IsA(p0, CustomPath) ? 14 : IsA(p0, IndexPath) ? 15 : 0) : i0 == 6 ? f64_u64(p0 != NULL ? ((const RelOptInfo *) p0)->tuples : cpu_operator_cost) : i0 == 7 ? f64_u64(p0 != NULL ? seq_page_cost : (double) MAXIMUM_ALIGNOF) : i0 == 8 ? (uint64) (bms_membership((const Bitmapset *) p0) == BMS_MULTIPLE) : i0 == 9 ? (uint64) (p0 != NULL && IsA(p0, List) && list_length((const List *) p0) > 0 && IsA(linitial((const List *) p0), Const)) : i0 == 10 ? (uint64) (((const SiftAggFuseArm *) p0)->spec != NULL && ((const SiftAggFuseArm *) p0)->spec->marker != NULL) : i0 == 11 ? (uint64) planner_rt_fetch((Index) (uintptr_t) p1, (PlannerInfo *) p0)->inh : i0 == 12 ? sift_col_def_arrlen_head(&((const SiftColSchema *) p0)->cols[(uintptr_t) p1]) : i0 == 13 ? (uint64) sift_keymap_type(TupleDescAttr(RelationGetDescr((Relation) p0), (int) (uintptr_t) p1 - 1)->atttypid) : (uint64) (i0 == 14 ? MAXALIGN(sizeof(SiftJoinParDsm)) : i0 == 15 ? sizeof(SiftAggLeaves) : i0 == 16 ? offsetof(SiftAggFuseCohort, arms) : i0 == 17 ? sizeof(SiftCcPolicy) : i0 == 18 ? sizeof(SiftStarDim) : sizeof(SiftDateBin));
	if (op == 2) {
		if (i0 == 0) {
			const Const *c = p0;
			uint64		v = c->constisnull ? 0 : c->consttype == BOOLOID ? (uint64) DatumGetBool(c->constvalue) : c->consttype == INT2OID ? (uint64) (int64) DatumGetInt16(c->constvalue) : (c->consttype == INT4OID || c->consttype == DATEOID) ? (uint64) (int64) DatumGetInt32(c->constvalue) : (c->consttype == INT8OID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID) ? (uint64) DatumGetInt64(c->constvalue) : c->consttype == FLOAT8OID ? f64_u64(DatumGetFloat8(c->constvalue)) : 0;
			memcpy(o, (uint64[4]) {c->constisnull, c->consttype, (uint64) c->constvalue, v}, 32);
		} else if (i0 == 1)
			memcpy(o, (uint64[5]) {((const FuncExpr *) p0)->funcid, ((const FuncExpr *) p0)->funcresulttype, ((const FuncExpr *) p0)->funcretset, ((const FuncExpr *) p0)->inputcollid, (uintptr_t) ((const FuncExpr *) p0)->args}, 40);
		else if (i0 == 2)
			memcpy(o, (uint64[4]) {((const OpExpr *) p0)->opno, ((const OpExpr *) p0)->opfuncid, ((const OpExpr *) p0)->opresulttype, (uintptr_t) ((const OpExpr *) p0)->args}, 32);
		else if (i0 == 3)
			memcpy(o, (uint64[6]) {((const Var *) p0)->varno, (uint64) (int64) ((const Var *) p0)->varattno, ((const Var *) p0)->varlevelsup, ((const Var *) p0)->vartype, (uint64) (int64) ((const Var *) p0)->vartypmod, ((const Var *) p0)->varcollid}, 48);
		else if (i0 == 4)
			memcpy(o, (uint64[3]) {((const Param *) p0)->paramtype, ((const Param *) p0)->paramkind, ((const Param *) p0)->paramid}, 24);
		else if (i0 == 5)
			memcpy(o, (uint64[2]) {(uintptr_t) ((const NullTest *) p0)->arg, ((const NullTest *) p0)->nulltesttype == IS_NULL}, 16);
		else if (i0 == 6)
			memcpy(o, (uint64[2]) {((const BoolExpr *) p0)->boolop, (uintptr_t) ((const BoolExpr *) p0)->args}, 16);
		else if (i0 == 7)
			memcpy(o, (uint64[5]) {((const Aggref *) p0)->aggdistinct != NIL, (uintptr_t) ((const Aggref *) p0)->args, ((const Aggref *) p0)->aggtype, ((const Aggref *) p0)->aggstar, ((const Aggref *) p0)->aggfnoid}, 40);
		else if (i0 == 8)
			memcpy(o, (uint64[4]) {(uintptr_t) ((const ScalarArrayOpExpr *) p0)->args, ((const ScalarArrayOpExpr *) p0)->opno, ((const ScalarArrayOpExpr *) p0)->useOr, ((const ScalarArrayOpExpr *) p0)->inputcollid}, 32);
		else
			return ((const SubLink *) p0)->subLinkType == ANY_SUBLINK || ((const SubLink *) p0)->subLinkType == EXISTS_SUBLINK;
		return 1;
	}
	if (op == 3) {
		SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
		uint32		exp = 0;
		if (i0 == 0) {
			memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
			dsm->magic = SIFT_JPAR_MAGIC;
			BarrierInit(&dsm->build_barrier, 0);
			dsm->buf_cap = o[0];
			dsm->nparticipants = (uint32) o[1];
		} else if (i0 == 1)
			return pg_atomic_compare_exchange_u32(&dsm->build_claimed, &exp, 1);
		else if (i0 == 2 || i0 == 4) {
			pg_write_barrier();
			pg_atomic_write_u32(i0 == 2 ? &dsm->error_flag : &dsm->shared_ready, (i0 == 2 || p1 != NULL) ? 1 : 0);
		} else if (i0 == 3 || i0 == 5) {
			if (i0 == 5)
				pg_read_barrier();
			return pg_atomic_read_u32(i0 == 3 ? &dsm->error_flag : &dsm->shared_ready) != 0;
		} else if (i0 == 6)
			memcpy(o, (uint64[10]) {dsm->nparticipants, dsm->buf_cap, dsm->buf_used, dsm->rec_count, (uintptr_t) &dsm->buf_used, (uintptr_t) &dsm->rec_count, (uintptr_t) &dsm->build_rows.value, (uintptr_t) &dsm->peak_bytes.value, (uintptr_t) &dsm->partitions.value, MAXALIGN(sizeof(SiftJoinParDsm))}, 80);
		else if (i0 == 7) {
			pg_atomic_fetch_add_u32(&dsm->participants, 1);
			pg_atomic_fetch_add_u64(&dsm->probe_rows, ((const SiftGraceStats *) p1)->probe_rows);
			pg_atomic_fetch_add_u64(&dsm->spilled_bytes, ((const SiftGraceStats *) p1)->spilled_bytes);
		} else if (i0 == 8) {
			*(SiftGraceStats *) p1 = (SiftGraceStats) {.build_rows = pg_atomic_read_u64(&dsm->build_rows), .probe_rows = pg_atomic_read_u64(&dsm->probe_rows), .spilled_bytes = pg_atomic_read_u64(&dsm->spilled_bytes), .peak_bytes = pg_atomic_read_u64(&dsm->peak_bytes), .partitions = pg_atomic_read_u32(&dsm->partitions)};
			return pg_atomic_read_u32(&dsm->workers);
		} else if (i0 == 9)
			pg_atomic_fetch_add_u32(&dsm->workers, 1);
		else if (i0 == 11)
			sift_stat_add((SiftStat) (uintptr_t) p0, (int64) (uintptr_t) p1);
		return IsParallelWorker();
	}
	if (op == 4) {
		if (i0 == 0) {
			const Query *q = p0;
			uint64		fl = (q->rowMarks != NIL ? 1ULL : 0ULL) | (q->hasModifyingCTE ? 2ULL : 0ULL) | (q->cteList != NIL ? 4ULL : 0ULL) | (q->hasSubLinks ? 8ULL : 0ULL) | (q->hasWindowFuncs ? 16ULL : 0ULL) | (q->groupingSets != NIL ? 32ULL : 0ULL) | (q->distinctClause != NIL ? 64ULL : 0ULL) | (q->havingQual != NULL ? 128ULL : 0ULL) | (q->setOperations != NULL ? 256ULL : 0ULL) | (q->hasRowSecurity ? 512ULL : 0ULL) | (q->hasAggs ? 1024ULL : 0ULL) | (q->hasDistinctOn ? 2048ULL : 0ULL) | (q->hasTargetSRFs ? 4096ULL : 0ULL) | (q->groupClause != NIL ? 8192ULL : 0ULL) | (XactIsoLevel == XACT_SERIALIZABLE ? 16384ULL : 0ULL) | (sift_enable_agg ? 32768ULL : 0ULL) | (sift_agg_scope ? 65536ULL : 0ULL) | (sift_agg_force ? 131072ULL : 0ULL);
			memcpy(o, (uint64[8]) {q->commandType, fl, (uintptr_t) q->rtable, (uintptr_t) q->targetList, (uintptr_t) q->cteList, (uintptr_t) q->groupClause, (uintptr_t) q->distinctClause, (uintptr_t) (q->jointree ? q->jointree->fromlist : NIL)}, 64);
		} else if (i0 == 1) {
			const RangeTblEntry *rte = p0;
			uint64		fl = (rte->lateral ? 1U : 0U) | (rte->securityQuals != NIL ? 2U : 0U) | (rte->inh ? 4U : 0U) | (rte->security_barrier ? 8U : 0U) | (rte->tablesample != NULL ? 16U : 0U);
#if PG_VERSION_NUM >= 180000
			if (rte->rtekind == RTE_GROUP)
				fl |= 32U;
#endif
			memcpy(o, (uint64[7]) {rte->rtekind, rte->relid, fl, rte->ctelevelsup, (uintptr_t) (rte->eref && rte->eref->aliasname ? rte->eref->aliasname : ""), (uintptr_t) (rte->rtekind == RTE_CTE ? rte->ctename : NULL), (uintptr_t) rte->subquery}, 56);
		} else if (i0 == 2)
			memcpy(o, (uint64[5]) {(uintptr_t) ((const TargetEntry *) p0)->expr, (uint64) (int64) ((const TargetEntry *) p0)->resno, ((const TargetEntry *) p0)->resjunk, ((const TargetEntry *) p0)->ressortgroupref, (uintptr_t) (((const TargetEntry *) p0)->resname ? ((const TargetEntry *) p0)->resname : "")}, 40);
		else if (i0 == 3)
			memcpy(o, (uint64[5]) {(uintptr_t) (p0 ? ((const PlannerInfo *) p0)->parse : NULL), p0 ? ((const PlannerInfo *) p0)->query_level : 1, p0 ? ((const PlannerInfo *) p0)->simple_rel_array_size : 0, (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->simple_rel_array : NULL), (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->upper_targets[UPPERREL_DISTINCT] : NULL)}, 40);
		else if (i0 == 4)
			memcpy(o, (uint64[12]) {f64_u64(((const RelOptInfo *) p0)->rows), f64_u64(((const RelOptInfo *) p0)->tuples), f64_u64((double) ((const RelOptInfo *) p0)->pages), f64_u64(((const RelOptInfo *) p0)->allvisfrac), ((const RelOptInfo *) p0)->reltarget ? (uint64) (int64) ((const RelOptInfo *) p0)->reltarget->width : 32, ((const RelOptInfo *) p0)->part_scheme != NULL, (uintptr_t) ((const RelOptInfo *) p0)->cheapest_total_path, (uintptr_t) ((const RelOptInfo *) p0)->baserestrictinfo, (uintptr_t) ((const RelOptInfo *) p0)->pathlist, ((const RelOptInfo *) p0)->reloptkind, ((const RelOptInfo *) p0)->relid, bms_u64(((const RelOptInfo *) p0)->lateral_relids)}, 96);
		else if (i0 == 5)
			memcpy(o, (uint64[5]) {(uintptr_t) ((const CommonTableExpr *) p0)->ctename, ((const CommonTableExpr *) p0)->cterecursive, ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeAlways ? 1 : ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeNever ? 2 : 0, Max(((const CommonTableExpr *) p0)->cterefcount, 0), (uintptr_t) ((const CommonTableExpr *) p0)->ctequery}, 40);
		else if (i0 == 6)
			memcpy(o, (uint64[5]) {((const SortGroupClause *) p0)->tleSortGroupRef, ((const SortGroupClause *) p0)->eqop, ((const SortGroupClause *) p0)->sortop, ((const SortGroupClause *) p0)->nulls_first, ((const SortGroupClause *) p0)->hashable}, 40);
		else if (i0 == 7)
			memcpy(o, (uint64[3]) {(uintptr_t) ((const RestrictInfo *) p0)->clause, bms_u64(((const RestrictInfo *) p0)->required_relids), ((const RestrictInfo *) p0)->is_pushed_down}, 24);
		else
			memcpy(o, (uint64[6]) {f64_u64(((const Path *) p0)->rows), (uint64) (int64) ((const Path *) p0)->pathtarget->width, f64_u64(((const Path *) p0)->startup_cost), f64_u64(((const Path *) p0)->total_cost), (uint64) (int64) sift_pg_path_disabled_nodes(p0), ((const Path *) p0)->pathkeys != NIL}, 48);
		return 1;
	}
	if (op == 5) {
		Plan	   *p = (Plan *) p0;
		if (i0 == 0)
			memcpy(o, (uint64[10]) {(uintptr_t) p->lefttree, (uintptr_t) p->righttree, f64_u64(p->startup_cost), f64_u64(p->plan_rows), p->parallel_safe, IsA(p, Limit) ? 1 : IsA(p, SubqueryScan) ? 2 : IsA(p, Result) ? 3 : IsA(p, Gather) ? 4 : IsA(p, GatherMerge) ? 5 : IsA(p, Append) ? 6 : IsA(p, MergeAppend) ? 7 : IsA(p, CustomScan) ? 8 : IsA(p, Sort) ? 9 : 0, IsA(p, SubqueryScan) ? (uintptr_t) ((SubqueryScan *) p)->subplan : IsA(p, Append) ? (uintptr_t) ((Append *) p)->appendplans : IsA(p, MergeAppend) ? (uintptr_t) ((MergeAppend *) p)->mergeplans : IsA(p, CustomScan) ? (uintptr_t) ((CustomScan *) p)->custom_plans : IsA(p, Sort) ? (uint64) (int64) ((Sort *) p)->numCols : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->sortColIdx : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->sortOperators : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->collations : 0}, 80);
		else if (i0 == 1)
			p->lefttree = (Plan *) p1;
		else if (i0 == 2)
			p->righttree = (Plan *) p1;
		else if (i0 == 3)
			((SubqueryScan *) p)->subplan = (Plan *) p1;
		else if (i0 == 4)
			memcpy(o, (uint64[3]) {(uintptr_t) ((PlannedStmt *) p0)->planTree, (uintptr_t) ((PlannedStmt *) p0)->subplans, ((PlannedStmt *) p0)->parallelModeNeeded}, 24);
		else if (i0 == 5)
			((PlannedStmt *) p0)->planTree = (Plan *) p1;
		else if (i0 == 6) {
			((Query *) p0)->groupClause = (List *) p1;
			((Query *) p0)->distinctClause = NIL;
			((Query *) p0)->hasAggs = true;
		} else if (i0 == 7) {
			double		tot = 0.0;
			o[0] = (uint64) (int64) sift_plan_disabled(p0, &tot);
			o[1] = f64_u64(tot);
		} else
			list_nth_cell((List *) p0, (int) (i0 - 10))->ptr_value = (void *) p1;
		return 1;
	}
	if (op == 6) {
		const AggPlan *p = p0;
		if (i0 == 0)
			memcpy(o, (uint64[16]) {(uintptr_t) p->root, (uintptr_t) p->rel, (uintptr_t) p->index, (uintptr_t) p->part_leaves, (uintptr_t) p->scan, p->is_table, p->relid, (uintptr_t) p->text, (uint64) (int64) p->spec.key_runs, f64_u64(p->spec.key_share), p->spec.route != NULL, p->spec.route ? f64_u64(p->spec.route->share) : 0, f64_u64(p->rel ? p->rel->tuples : 0.0), f64_u64(p->rel ? p->rel->rows : 0.0), f64_u64(p->elem_rel ? p->elem_rel->tuples : 0.0), p->elem_rel != NULL}, 128);
		else if (i0 == 1)
			memcpy(o, (uint64[11]) {p->xseed && p->xseed->unnest, p->xseed ? p->xseed->elem.fn : 0, p->xseed ? (uint64) (int64) p->xseed->elem.group_leaf : (uint64) (int64) -1, p->xseed ? (uint64) (int64) p->xseed->elem.attno : 0, p->rel ? p->rel->relid : 0, p->index ? (uint64) Min(p->index->ncolumns, INDEX_MAX_KEYS) : 0, (uintptr_t) (p->index ? p->index->indexkeys : NULL), (uint64) (int64) p->sch.natts, (uintptr_t) p->leaves.first, (uintptr_t) p->leaves.schema, p->why}, 88);
		else if (i0 == 2)
			((AggPlan *) p0)->batch_ok = true;
		else if (i0 == 3) {
			const PlanState *ps = p0;
			const CustomScan *cs = IsA(ps->plan, CustomScan) ? (const CustomScan *) ps->plan : NULL;
			memcpy(o, (uint64[4]) {cs && cs->methods == &sift_agg_two_plan_methods, (uintptr_t) (cs && cs->methods == &sift_agg_two_plan_methods ? sift_agg_two_input_states((const CustomScanState *) ps) : NULL), cs && sift_is_agg_scan(cs), (uintptr_t) (IsA(ps, CteScanState) ? ((const CteScanState *) ps)->cteplanstate : NULL)}, 32);
		} else if (i0 == 4) {
			const SiftAggRel *rel = p0;
			if (rel->table != NULL || rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->array_length)
				return 0;
			*(SiftAggLeaves *) p1 = (SiftAggLeaves) {.schema = rel->colrel->schema, .first = rel->colrel->first, .nleaves = rel->colrel->nleaves, .json = rel->colrel->json};
		} else if (i0 == 8)
			return sift_agg_part_prune_at_start(&p->spec);
		else if (i0 == 9) {
			const SiftAggScanStats *st = p0;
			memcpy(o, (uint64[8]) {st->heap_vet_rows, st->heap_vet_blocks, st->heap_rows_dead, (uintptr_t) st->heap_vet_why, st->heap_reread_rows, st->grans, st->grans_pruned_zone, st->grans_pruned_skip}, 64);
		} else if (i0 >= 10) {
			const SiftAggBin *b = sift_agg_key_bin(p0, (int) (i0 - 10));
			if (b == NULL)
				return 0;
			memcpy(o, (uint64[3]) {(uint64) (int64) b->status, (uint64) b->origin, sift_calendar_stride_ok(b->stride_us)}, 24);
		} else
			memcpy(o, (uint64[9]) {((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel, ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel, (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys, ((const ScopeShow *) p0)->spec->once, ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const, (uintptr_t) ((const ScopeShow *) p0)->fallback}, 72);
		return 1;
	}
	if (op == 7) {
		if (i0 >= 1000)
			return ((uint64) sift_agg_spec_part_oid(p0, (int) (i0 - 1000)) << 1) | (sift_agg_spec_part_is_table(p0, (int) (i0 - 1000)) ? 1U : 0U);
		const AggPlan *p = p0;
		Oid			oid = sift_agg_spec_part_oid(&p->spec, (int) i0);
		IndexOptInfo *ix = NULL;
		foreach_ptr(IndexOptInfo, cand, ((const RelOptInfo *) p1)->indexlist)
			if (cand->indexoid == oid)
				ix = cand;
		return ((uint64) oid << 32) | (sift_agg_spec_part_is_table(&p->spec, (int) i0) ? 1U : 0U) | (ix && ix->indexprs != NIL ? 2U : 0U) | (ix && ix->indpred != NIL ? 4U : 0U) | (ix ? ((uint64) ix->ncolumns << 8) | ((uint64) ix->nkeycolumns << 16) : 0);
	}
	foreach_ptr(IndexOptInfo, ix, ((const RelOptInfo *) p0)->indexlist)
		if (ix->indexoid == (Oid) (uintptr_t) p1)
			return (uint64) (int64) ix->indexkeys[i0];
	return 0;
}
