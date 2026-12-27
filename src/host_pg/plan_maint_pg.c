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
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/join/ffi.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/ffi.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/plan_bridge.h"

typedef struct PlanHookCtx {
	SIFT_PLANNER_SAVED;
} PlanHookCtx;

typedef struct FuseRegSlot {
	MemoryContextCallback cb;
	void	   *estate;
	SiftAggFuseReg reg;
} FuseRegSlot;

planner_hook_type cte_prev_planner_hook;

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

#include "host_pg/typed_leaves.h"
SiftStatus sift_pg_plan_hybrid_b_chunk(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_hybrid_b_chunk(p_0, (SiftHybridHitFn) p_1, p_2, (*u_0) != 0)); }
SiftStatus sift_pg_plan_hybrid_b_chunk_pages(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_hybrid_b_chunk_pages(p_0, (SiftHybridPageFn) p_1, p_2)); }
SiftStatus sift_pg_plan_sift_asof_next(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((SiftAsofNext) p_0) (p_1, p_2)); }
SiftStatus sift_pg_plan_star_lazy_probe(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_star_lazy_probe(p_0, p_1, p_2)); }
SiftStatus sift_pg_plan_agg_star_fit_raw_push(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_star_fit_raw_push(p_0, p_1, (int) i_1, *(const SiftStarPush *) p_2, p_3)); }
SiftStatus sift_pg_plan_agg_star_fit_push(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_star_fit_push(p_0, p_1, (int) i_1, p_2)); }
SiftStatus sift_pg_plan_spill_get(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_spill_get(p_0, (uint32) (*u_0), p_1, p_2, p_3, p_4)); }
SiftStatus sift_pg_plan_gj_bits_get(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_gj_bits_get(p_0, (*u_0))); }
SiftStatus sift_pg_plan_sift_join_match_fn(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((SiftJoinMatchFn) p_0) (p_1, p_2)); }
SiftStatus sift_pg_plan_spill_create(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) sift_spill_create(p_0, (uint32) (*u_0)))); }
SiftStatus sift_pg_plan_gj_bits_open(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) sift_gj_bits_open(p_0))); }
SiftStatus sift_pg_plan_rs_own(void *p_0, void *p_1, void *p_3, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) sift_rs_own(p_0, p_1, (void (*) (void *)) p_3))); }
SiftStatus sift_pg_plan_mem_allocset_create(void *p_0, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) sift_mem_allocset_create(p_0, p_2))); }
SiftStatus sift_pg_plan_memory_context_switch_to(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) MemoryContextSwitchTo(p_0))); }
SiftStatus sift_pg_plan_list_make1(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) list_make1(makeString(pstrdup(p_0))))); }
SiftStatus sift_pg_plan_expression_tree_mutator(void *p_0, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) expression_tree_mutator(p_0, plan_length_vars_cb, p_2))); }
SiftStatus sift_pg_plan_lappend(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) lappend(p_0, makeString(pstrdup(p_1))))); }
SiftStatus sift_pg_plan_make_var(int64 i_1, uint64 *u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) makeVar((Index) (*u_0), (AttrNumber) i_1, (Oid) u_1, -1, InvalidOid, 0))); }
SiftStatus sift_pg_plan_hybrid_b_emit(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hybrid_b_emit(p_0, (SiftHybridSink) p_1, p_2)); }
SiftStatus sift_pg_plan_sift_asof_retain(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftAsofRetain) p_0) (p_1, u_0)); }
SiftStatus sift_pg_plan_star_lazy_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_star_lazy_close(p_0)); }
SiftStatus sift_pg_plan_spill_put(void *p_0, void *p_1, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_spill_put(p_0, (uint32) u_0, u_1, p_1, (uint32) u_2)); }
SiftStatus sift_pg_plan_spill_rewind(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_spill_rewind(p_0, (uint32) u_0)); }
SiftStatus sift_pg_plan_spill_drop(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_spill_drop(p_0, (uint32) u_0)); }
SiftStatus sift_pg_plan_spill_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_spill_free(p_0)); }
SiftStatus sift_pg_plan_gj_bits_set(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_gj_bits_set(p_0, u_0)); }
SiftStatus sift_pg_plan_gj_bits_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_gj_bits_close(p_0)); }
SiftStatus sift_pg_plan_sift_star_unmatched_fn(void *p_0, void *p_1, void *p_2, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftStarUnmatchedFn) p_0) (p_1, (int) i_1, p_2)); }
SiftStatus sift_pg_plan_list_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(list_free(p_0)); }
SiftStatus sift_pg_plan_agg_unnest_array_rte(void *p_0, void *p_1, void *p_2, int64 *i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		sift_agg_unnest_array_rte(p_0, p_1);
		(*u_0) = exprType(p_0);
		(*i_1) = ((const RangeTblFunction *) p_2)->funccolcount;
	);
}
SiftStatus sift_pg_plan_agg_numeric_nan(void *p_0, void **p_1, void **p_2, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftVec *v = p_0;
		Datum		d = u_1 != 0 ? sift_agg_numeric_nan() : (v->type == SVEC_DATUM ? ((const Datum *) v->data)[u_0] : sift_agg_native_datum(v, (uint16) u_0, NUMERICOID, v->scale));
		bytea	   *w = sift_distinct_numeric_wire(d);
		(*p_1) = w;
		(*p_2) = VARDATA(w);
		(*u_2) = VARSIZE(w) - VARHDRSZ;
	);
}
SiftStatus sift_pg_plan_date_to_ts(int64 i_0, int64 *i_1, int64 *i_2, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		DateADT		d = (DateADT) i_0;
		int64		tz = (*u_0) == 0 ? (date2j((int) i_0, 1, 1) - POSTGRES_EPOCH_JDATE) : (*u_0) == 1 ? sift_date_to_ts(d, &ovf) : sift_date_to_tz(d, &ovf);
		(*i_1) = tz;
		(*i_2) = ovf;
		if ((*u_0) == 3)
			(*u_0) = (ovf == 0 && !TIMESTAMP_NOT_FINITE(tz) && tz > MIN_TIMESTAMP + USECS_PER_DAY && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz))) == d && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz - 1))) < d);
	);
}
SiftStatus sift_pg_plan_datum_get_timestamp(int64 *i_0, int64 *i_1, int64 i_2, int64 i_3, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	step = {.time = i_3, .day = (int32) i_2, .month = (int32) (*i_1)};
		if (u_3 == 0)
			(*i_1) = u_0 == F_DATE_TRUNC_TEXT_TIMESTAMP ? DatumGetTimestamp(DirectFunctionCall2(timestamp_trunc, (Datum) u_1, TimestampGetDatum((*i_0)))) : u_0 == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? DatumGetTimestampTz(DirectFunctionCall2(timestamptz_trunc, (Datum) u_1, TimestampTzGetDatum((*i_0)))) : DatumGetTimestampTz(DirectFunctionCall3(timestamptz_trunc_zone, (Datum) u_1, TimestampTzGetDatum((*i_0)), (Datum) u_2));
		else
			(*i_0) = u_0 == F_DATE_TRUNC_TEXT_TIMESTAMP ? DatumGetTimestamp(DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum((*i_0)), IntervalPGetDatum(&step))) : u_0 == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? DatumGetTimestampTz(DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum((*i_0)), IntervalPGetDatum(&step))) : DatumGetTimestampTz(DirectFunctionCall3(timestamptz_pl_interval_at_zone, TimestampTzGetDatum((*i_0)), IntervalPGetDatum(&step), (Datum) u_1));
	);
}
SiftStatus sift_pg_plan_get_opcode(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = get_opcode((Oid) (*u_0))); }
SiftStatus sift_pg_plan_get_commutator(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = get_commutator((Oid) (*u_0))); }
SiftStatus sift_pg_plan_get_negator(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = get_negator((Oid) (*u_0))); }
SiftStatus sift_pg_plan_lookup_type_cache(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = lookup_type_cache((Oid) (*u_0), TYPECACHE_BTREE_OPFAMILY)->btree_opf); }
SiftStatus sift_pg_plan_get_op_opfamily_strategy(uint64 *u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) get_op_opfamily_strategy((Oid) (*u_0), (Oid) u_1)); }
SiftStatus sift_pg_plan_expr_type(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) exprType(p_0)); }
SiftStatus sift_pg_plan_lookup_type_cache_6_6(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) lookup_type_cache((Oid) (*u_0), TYPECACHE_RANGE_INFO)); }
SiftStatus sift_pg_plan_wait_event_extension_new(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = WaitEventExtensionNew("SiftJoinParBarrier")); }
SiftStatus sift_pg_plan_limit(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) sift_limit(star_join_parts, STAR_MAX_PARTS)); }
SiftStatus sift_pg_plan_get_element_type(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) get_element_type(exprType(p_0))); }
SiftStatus sift_pg_plan_oid_is_valid(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (OidIsValid((Oid) (*u_0)) && get_collation_isdeterministic((Oid) (*u_0)))); }
SiftStatus sift_pg_plan_func_volatile(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (func_volatile((Oid) (*u_0)) == PROVOLATILE_IMMUTABLE && func_strict((Oid) (*u_0)))); }
SiftStatus sift_pg_plan_contain_volatile_functions(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((contain_volatile_functions(p_0) || contain_subplans(p_0) || agg_node_may_raise(p_0) || exprType(p_0) != BOOLOID) ? NIL : pull_var_clause(p_0, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))); }
SiftStatus sift_pg_plan_datum_get_cstring(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) (*u_0)))); }
SiftStatus sift_pg_plan_text_datum_get_cstring(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) TextDatumGetCString((Datum) (*u_0))); }
SiftStatus sift_pg_plan_text_datum_get_cstring_7_0(void **p_0, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		char	   *str = TextDatumGetCString((Datum) u_0);
		(*p_0) = downcase_truncate_identifier(str, strlen(str), false);
	);
}
SiftStatus sift_pg_plan_datum_get_interval_p(int64 *i_1, int64 *i_2, int64 *i_3, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Interval *iv = DatumGetIntervalP((Datum) u_0);
		(*u_1) = !INTERVAL_NOT_FINITE(iv);
		(*i_1) = iv->month;
		(*i_2) = iv->day;
		(*i_3) = iv->time;
	);
}
SiftStatus sift_pg_plan_xtime_bound(int64 *i_1, int64 *i_2, int64 *i_3, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			strat = (int) (*i_1);
		int64		k = 0;
		(*i_2) = xtime_bound((Oid) u_0, (Oid) u_1, (Datum) u_2, &strat, &k);
		(*i_1) = strat;
		(*i_3) = k;
	);
}
SiftStatus sift_pg_plan_datum_get_float8(uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		double		v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, (Datum) (*u_0)));
		(*u_1) = f64_u64(v);
		(*u_0) = isfinite(v) && DatumGetBool(DirectFunctionCall2(numeric_eq, (Datum) (*u_0), DirectFunctionCall1(float8_numeric, Float8GetDatum(v))));
	);
}
SiftStatus sift_pg_plan_barrier_init(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;

		BarrierInit(&dsm->build_barrier, 0);
	);
}
SiftStatus sift_pg_plan_barrier_attach(void *p_0, int64 *i_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;

		(*i_1) = BarrierAttach(&dsm->build_barrier);
	);
}
SiftStatus sift_pg_plan_barrier_detach(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;

		BarrierDetach(&dsm->build_barrier);
	);
}
SiftStatus sift_pg_plan_barrier_arrive_and_wait(void *p_0, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;

		BarrierArriveAndWait(&dsm->build_barrier, (uint32) u_0);
	);
}
SiftStatus sift_pg_plan_shm_register_before_exit(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_shm_register_before_exit(plan_jpar_guard_exit_cb, 0)); }
SiftStatus sift_pg_plan_sift_jpar_build_fn(void *p_0, void *p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		bool		ok = u_0 != 0;
		{
			((SiftJparBuildFn) p_0) (p_1, ok, &ok);
			(*u_1) = ok;
		}
	);
}
SiftStatus sift_pg_plan_agg_type_native(int64 *i_1, uint64 u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			bool		nat = sift_agg_type_native((Oid) u_0);
			(*u_1) = nat;
			(*u_2) = !nat && get_typbyval((Oid) u_0);
			(*u_3) = (uint32) sift_agg_class((Oid) u_0);
			(*i_1) = nat ? 0 : get_typlen((Oid) u_0);
		}
	);
}
SiftStatus sift_pg_plan_distinct_numeric_wire(void **p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;

		{
			bytea	   *w = sift_distinct_numeric_wire(v);
			(*p_1) = VARDATA(w);
			(*u_1) = VARSIZE(w) - VARHDRSZ;
		}
	);
}
SiftStatus sift_pg_plan_pg_detoast_datum(void **p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;

		{
			struct varlena *t = pg_detoast_datum((struct varlena *) DatumGetPointer(v));
			(*p_1) = t;
			(*u_1) = VARSIZE(t);
		}
	);
}
SiftStatus sift_pg_plan_pg_detoast_datum_packed(void **p_1, void **p_2, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;

		{
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));
			(*p_1) = VARDATA_ANY(t);
			(*u_1) = VARSIZE_ANY_EXHDR(t);
			(*p_2) = (Pointer) t != DatumGetPointer(v) ? t : NULL;
		}
	);
}
SiftStatus sift_pg_plan_int_key(int64 *i_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;

		(*i_1) = sift_int_key((Oid) u_1, v);
	);
}
SiftStatus sift_pg_plan_datum_get_uuidp(void **p_1, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;

		(*p_1) = DatumGetUUIDP(v)->data;
	);
}
SiftStatus sift_pg_plan_slot_getattr(void *p_0, int64 i_1, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		bool		isnull = false;
		{
			(*u_0) = (uint64) slot_getattr(p_0, (int) i_1, &isnull);
			(*u_1) = isnull;
		}
	);
}
SiftStatus sift_pg_plan_int_key_9_7(void *p_0, int64 *i_1, int64 *i_2, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;
		bool		isnull = false;
		{
			RangeBound	lo, hi;
			range_deserialize(p_0, DatumGetRangeTypeP(v), &lo, &hi, &isnull);
			(*u_2) = (isnull ? 1U : 0U) | (lo.infinite ? 2U : 0U) | (lo.inclusive ? 4U : 0U) | (hi.infinite ? 8U : 0U) | (hi.inclusive ? 16U : 0U);
			(*i_1) = lo.infinite ? 0 : sift_int_key((Oid) u_1, lo.val);
			(*i_2) = hi.infinite ? 0 : sift_int_key((Oid) u_1, hi.val);
		}
	);
}
SiftStatus sift_pg_plan_conn_integer_type(uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			t = (Oid) u_0, c = (Oid) u_1;
		bool		dom = getBaseType(t) != t;
		(*u_2) = (dom ? 1U : 0U) | ((!sift_conn_integer_type(t) && t != BPCHAROID && !dom && !sift_keymap_type(t) && strcmp(format_type_be(t), "citext") == 0) ? 2U : 0U) | ((t != UUIDOID && sift_keymap_type(t) && OidIsValid(c) && !get_collation_isdeterministic(c)) ? 4U : 0U);
	);
}
SiftStatus sift_pg_plan_scan_key_entry_initialize(void *p_0, int64 i_1, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(ScanKeyEntryInitialize(p_0, 0, (AttrNumber) i_1, BTEqualStrategyNumber, InvalidOid, (Oid) u_0, (RegProcedure) u_1, (Datum) u_2)); }
SiftStatus sift_pg_plan_keystore_open(int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_keystore_open((Oid) (*u_0), (LOCKMODE) i_1)); }
SiftStatus sift_pg_plan_keystore_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_keystore_close(p_0)); }
SiftStatus sift_pg_plan_keystore_find(void *p_0, void **p_1, void **p_2, int64 i_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 u_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	rel = p_0;
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) i_1 - 1);
		(*u_1) = att->atttypid;
		(*u_2) = att->attcollation;
		(*p_1) = NameStr(att->attname);
		(*p_2) = RelationGetRelationName(rel);
		(*u_0) = u_3 != 0 ? sift_keystore_find(rel, (AttrNumber) i_1) : InvalidOid;
	);
}
SiftStatus sift_pg_plan_keystore_refresh(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_keystore_refresh(p_0)); }
SiftStatus sift_pg_plan_keystore_intern(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_keystore_intern(p_0, p_1, p_2, p_3)); }
SiftStatus sift_pg_plan_keystore_find_code(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) sift_keystore_find_code(p_0, p_1, (uint32) (*u_0))); }
SiftStatus sift_pg_plan_keystore_string(void *p_0, void **p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		uint32		len = 0;
		(*p_1) = (void *) sift_keystore_string(p_0, (uint32) u_0, &len);
		(*u_1) = len;
	);
}
SiftStatus sift_pg_plan_sift_damage_other_data(void *p_0, int64 i_1, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		if ((Oid) u_0 == UUIDOID) {
			if (u_1 != UUID_LEN)
				SIFT_DAMAGE_OTHER_DATA(errmsg("the scope key store of a uuid column holds code %lld of %u bytes", (long long) i_1, (uint32) u_1));
			pg_uuid_t  *u = palloc(UUID_LEN);
			memcpy(u->data, p_0, UUID_LEN);
			(*u_2) = (uint64) UUIDPGetDatum(u);
		} else
			(*u_2) = (uint64) PointerGetDatum(cstring_to_text_with_len(p_0, (int) u_1));
	);
}
SiftStatus sift_pg_plan_keystore_need(void *p_0, void *p_1, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_keystore_need(p_0, p_1, (AttrNumber) i_1)); }
SiftStatus sift_pg_plan_scope_specs(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_scope_specs(p_0)); }
SiftStatus sift_pg_plan_scope_relation(void *p_0, void *p_1, void *p_2, void **p_3, int64 i_1, int64 *i_2, int64 *i_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = NULL;
		AttrNumber	m = 0, k = 0;
		sift_scope_relation(p_0, p_1, ((SiftScopeSpecs *) p_2)->s[i_1], &r, &m, &k);
		(*p_3) = r;
		(*i_2) = m;
		(*i_3) = k;
	);
}
SiftStatus sift_pg_plan_keystore_ensure_all(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_keystore_ensure_all(p_0, p_1)); }
SiftStatus sift_pg_plan_table_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_close(p_0, NoLock)); }
SiftStatus sift_pg_plan_list_free_deep(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(list_free_deep(p_0)); }
SiftStatus sift_pg_plan_cte_plan_query(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_query(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1))); }
SiftStatus sift_pg_plan_cte_prepare_cte_variant(void *p_0, void *p_1, void *p_2, void *p_3, void **p_5, uint64 *u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_prepare_cte_variant(p_0, p_1, p_2, (*u_0) != 0, u_1 != 0, p_3, (MemoryContext *) p_5)); }
SiftStatus sift_pg_plan_cte_plan_dimension_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_7, void *p_8, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_dimension_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2, p_3, (*u_0) != 0, p_4, p_5, p_7, p_8)); }
SiftStatus sift_pg_plan_cte_plan_union_buckets_alternative(void *p_0, void *p_1, void *p_3, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_union_buckets_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_3)); }
SiftStatus sift_pg_plan_cte_plan_plain_in(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_6, uint64 *u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_plain_in(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2, p_3, p_4, p_6, (*u_0) != 0, u_1 != 0)); }
SiftStatus sift_pg_plan_cte_plan_cte_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_8, void *p_9, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_cte_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2, p_3, p_4, p_5, p_6, p_8, p_9, (Query *) (uintptr_t) (*u_0))); }
SiftStatus sift_pg_plan_cte_plan_lateral_share_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_9, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_lateral_share_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2, p_3, p_4, p_5, p_6, p_7, p_9, (const PlannedStmt *) (uintptr_t) (*u_0))); }
SiftStatus sift_pg_plan_cte_scan_memo_table(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_cte_scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead))); }
SiftStatus sift_pg_plan_cte_mark_join_origins(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_cte_mark_join_origins(p_0)); }
SiftStatus sift_pg_plan_copy_object(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) copyObject(p_0)); }
SiftStatus sift_pg_plan_agg_prune_grouping_sets(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_prune_grouping_sets(p_0)); }
SiftStatus sift_pg_plan_agg_normalize_or_membership(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_normalize_or_membership(p_0)); }
SiftStatus sift_pg_plan_json_build_object_swap(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_json_build_object_swap(p_0)); }
SiftStatus sift_pg_plan_cte_discover_scans(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cte_discover_scans(p_0, p_1)); }
SiftStatus sift_pg_plan_hash_destroy(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(hash_destroy(p_0)); }
SiftStatus sift_pg_plan_agg_drop_unused_laterals(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_drop_unused_laterals(p_0)); }
SiftStatus sift_pg_plan_agg_plain_grouping_sets(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_plain_grouping_sets(p_0)); }
SiftStatus sift_pg_plan_cte_restore_join_origins(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cte_restore_join_origins(p_0, p_1)); }
SiftStatus sift_pg_plan_sift_plan_count(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_PLAN_COUNT(lateral_copies)); }
SiftStatus sift_pg_plan_agg_top_attno_of(void *p_0, void *p_1, int64 *i_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*i_1) = sift_agg_top_attno_of(p->root, p_1, p->rel->relid, (AttrNumber) (*i_1));
	);
}
SiftStatus sift_pg_plan_agg_spec_of_source(void *p_0, void *p_1, void *p_2, int64 i_1, int64 i_2, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			RelOptInfo *leaf = p_1;
			int			k = (int) i_1, kind = (int) i_2;
			double		groups = u64_f64(u_0);
			SiftRsPartLeafPrice *out = p_2;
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
		}
	);
}
SiftStatus sift_pg_plan_agg_part_prune_start_share(void *p_0, int64 i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*u_0) = f64_u64(sift_agg_part_prune_start_share(p->root, &p->spec, (int) i_1));
	);
}
SiftStatus sift_pg_plan_agg_agg_price(void *p_0, void **p_1, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			AggPlan    *mp = p_0;
			if (mp->scan == NULL)
				mp->scan = palloc0(sizeof(SiftAggAggPrice));
			if (u_0 != 0)
				*(SiftAggAggPrice *) mp->scan = sift_agg_agg_price(mp->root, mp->rel, mp->index, &mp->spec);
			(*p_1) = (void *) mp->scan;
		}
	);
}
SiftStatus sift_pg_plan_agg_scope_plan_route_share(void *p_0, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*u_0) = f64_u64(sift_agg_scope_plan_route_share(p, u64_f64((*u_0))));
	);
}
SiftStatus sift_pg_plan_agg_rows_source_scan_price(void *p_0, uint64 *u_0, uint64 *u_1, uint64 u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			SiftAggRelSource src = {.reloid = p->relid, .is_table = p->is_table, .ix = p->index};
			Cost		c0 = 0.0, c1 = 0.0;
			if (u_2 == 0)
				sift_agg_rows_source_scan_price(p->root, p->rel, &src, &p->spec, &c0, &c1);
			else if (!p->is_table)
				sift_agg_price_cost(sift_agg_plan_bound_scan(p_0), u64_f64((*u_0)), &c0, &c1);
			else
				sift_agg_table_spec_cost(p->root, p->rel, p->relid, &p->spec, u64_f64((*u_0)), &c0, &c1);
			(*u_0) = f64_u64(c0);
			(*u_1) = f64_u64(c1);
		}
	);
}
SiftStatus sift_pg_plan_agg_text_cost(void *p_0, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			double		touch = 1.0;
			(*u_1) = f64_u64(sift_agg_text_cost(p->root, p->rel, p->text, p->text_quals, p->text_queries, &touch));
			(*u_0) = f64_u64(touch);
		}
	);
}
SiftStatus sift_pg_plan_strip_disable_cost(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = f64_u64(sift_strip_disable_cost(sift_agg_dim_cost(NULL, p_0, NULL)))); }
SiftStatus sift_pg_plan_agg_text_cost_21_8(void *p_0, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			double		touch = 1.0;
			(*u_1) = f64_u64(sift_agg_text_cost(p->root, p->rel, p->text, p->text_quals, p->text_queries, &touch));
			(*u_0) = f64_u64(touch);
		}
	);
}
SiftStatus sift_pg_plan_get_tle_by_resno(void *p_0, int64 i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const TargetEntry *tle = get_tle_by_resno(((const Plan *) p_0)->targetlist, (AttrNumber) i_1);
		int16		len = 0;
		bool		byval = false;
		(*u_0) = 0;
		if (tle != NULL) {
			get_typlenbyval(exprType((Node *) tle->expr), &len, &byval);
			(*u_0) = !(len == -2 || (byval && (len < 1 || len > (int16) sizeof(Datum))));
		}
	);
}
SiftStatus sift_pg_plan_prepare_sort_support_from_ordering_op(uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SortSupportData ssup = {.ssup_cxt = CurrentMemoryContext, .ssup_collation = (Oid) u_1};
		PrepareSortSupportFromOrderingOp((Oid) u_0, &ssup);
		(*u_2) = (ssup.comparator == ssup_datum_signed_cmp || ssup.comparator == ssup_datum_int32_cmp || ssup.comparator == ssup_datum_unsigned_cmp);
	);
}
SiftStatus sift_pg_plan_make_node(void *p_0, void **p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Sort	   *srt = p_0;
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
		(*p_1) = &cs->scan.plan;
	);
}
SiftStatus sift_pg_plan_expression_tree_walker(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = expression_tree_walker(p_0, plan_grain_walker_cb, p_1)); }
SiftStatus sift_pg_plan_expression_tree_walker_23_1(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = expression_tree_walker(p_0, plan_distinct_walker_cb, p_1)); }
SiftStatus sift_pg_plan_query_tree_walker(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = query_tree_walker(p_0, plan_distinct_walker_cb, p_1, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES)); }
SiftStatus sift_pg_plan_contain_volatile_functions_23_3(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = contain_volatile_functions(p_0)); }
SiftStatus sift_pg_plan_check_stack_depth(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (check_stack_depth(), planstate_tree_walker(p_0, plan_fuse_deps_cb, p_1))); }
SiftStatus sift_pg_plan_datum_get_uint64(uint64 *u_0, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = DatumGetUInt64(hash_any_extended((const unsigned char *) u_0, 2 * sizeof(uint64), u_3))); }
SiftStatus sift_pg_plan_agg_group_exprs_of(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_agg_group_exprs_of(((AggPlan *) p_0)->root)); }
SiftStatus sift_pg_plan_agg_plan_table(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_plan_table(p_0, ((AggPlan *) p_0)->relid)); }
SiftStatus sift_pg_plan_agg_compile_on(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_compile_on(p_0, p_1, p_2)); }
SiftStatus sift_pg_plan_agg_plan_shape(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_plan_shape(p_0, p_1, p_2)); }
SiftStatus sift_pg_plan_agg_plan_index(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_plan_index(p_0, p_1)); }
SiftStatus sift_pg_plan_agg_source_open(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void **p_5, void **p_6, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PlannerInfo *root = p_0;
		RelOptInfo *fact = p_1;
		IndexOptInfo *ix = p_3;
		Oid			relid = ix != NULL ? ix->indexoid : planner_rt_fetch(fact->relid, root)->relid;
		AggPlan		p = {.root = root, .rel = fact, .out = p_2, .relid = relid, .index = ix};
		Relation	rel = sift_agg_source_open(relid, ix == NULL, AccessShareLock, NULL);
		(*u_0) = sift_agg_compile_fact_source(&p, p_4, rel);
		sift_agg_source_close(rel, ix == NULL, NoLock);
		*(SiftAggSpec *) (*p_5) = p.spec;
		*(List **) (*p_6) = p.scan_tlist;
	);
}
SiftStatus sift_pg_plan_agg_stage_target(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_stage_target(p_0, UPPERREL_DISTINCT, p_1)); }
SiftStatus sift_pg_plan_lappend_23_13(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = lappend((*p_2), get_sortgroupclause_expr(p_0, p_1))); }
SiftStatus sift_pg_plan_agg_lookup_paths(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_lookup_paths(p_0, p_1, p_2, NULL, p_3)); }
SiftStatus sift_pg_plan_agg_partition_paths(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_partition_paths(p_0, p_1, p_2, NULL, p_3)); }
SiftStatus sift_pg_plan_agg_scan_paths(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_scan_paths(p_0, p_1, p_2, NULL, p_3)); }
SiftStatus sift_pg_plan_memory_context_alloc_zero(void *p_0, void **p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		EState	   *es = p_0;
		FuseRegSlot *sl = MemoryContextAllocZero(es->es_query_cxt, sizeof(FuseRegSlot));
		sl->estate = es;
		sl->cb = (MemoryContextCallback) {.func = plan_fuse_reg_gone_cb, .arg = sl};
		MemoryContextRegisterResetCallback(es->es_query_cxt, &sl->cb);
		(*p_1) = &sl->reg;
	);
}
SiftStatus sift_pg_plan_memory_context_switch_to_24_1(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(((EState *) p_0)->es_query_cxt);
		((SiftAggFuseReg *) p_1)->arms = lappend(((SiftAggFuseReg *) p_1)->arms, p_2);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus sift_pg_plan_equal(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = equal(p_0, p_1)); }
SiftStatus sift_pg_plan_may_union(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (((const SiftAggFuseArm *) p_0)->may_union == NULL || ((const SiftAggFuseArm *) p_0)->may_union(p_0, p_1))); }
SiftStatus sift_pg_plan_agg_fuse_gates_fit(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_fuse_gates_fit(p_0)); }
SiftStatus sift_pg_plan_arm_mask(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftAggFuseOps *) p_0)->arm_mask(p_1, (int) i_1, p_2, p_3)); }
SiftStatus sift_pg_plan_index_open(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) index_open((Oid) (*u_0), AccessShareLock)); }
SiftStatus sift_pg_plan_psprintf(void *p_0, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) psprintf("%s (%s)", RelationGetRelationName((Relation) p_0), (const char *) p_2)); }
SiftStatus sift_pg_plan_deparse_expression(void *p_0, void *p_1, void *p_2, void *p_4, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) deparse_expression(p_0, set_deparse_context_plan(((ExplainState *) p_1)->deparse_cxt, ((PlanState *) p_2)->plan, p_4), ((ExplainState *) p_1)->verbose, false)); }
SiftStatus sift_pg_plan_consume(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftAggFuseOps *) p_0)->consume(p_1, (int) i_1, p_2, (uint16) u_0)); }
SiftStatus sift_pg_plan_explain_property_text(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyText(p_0, p_1, p_2)); }
SiftStatus sift_pg_plan_explain_property_integer(void *p_0, void *p_2, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyInteger(p_0, NULL, i_1, p_2)); }
SiftStatus sift_pg_plan_explain_property_uinteger(void *p_0, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyUInteger(p_0, NULL, u_0, p_2)); }
SiftStatus sift_pg_plan_agg_explain_heap_checks(void *p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_explain_heap_checks(p_0, u_0, u_1, p_1)); }
SiftStatus sift_pg_plan_index_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close(p_0, NoLock)); }
SiftStatus sift_pg_plan_agg_scope_runtime_stable_expr(void *p_0, void *p_1, int64 *i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		(*i_1) = agg_op_strategy((Oid) u_0, exprType(p_0));
		(*u_1) = sift_agg_scope_runtime_stable_expr(p_1);
	);
}
SiftStatus sift_pg_plan_agg_scope_scalar_dim(void *p_0, void *p_1, int64 *i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftScopeLayoutDimKind k = 0;
		(*i_1) = sift_agg_scope_scalar_dim(p_0, p_1, &k);
		(*u_0) = (uint32) k;
	);
}
SiftStatus sift_pg_plan_agg_scope_add_dim_filter(void *p_0, void *p_1, int64 i_1, uint64 *u_0, uint64 u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ScopePlan  *p = p_0;
		p->dim_set_exprs = lappend(p->dim_set_exprs, p_1);
		(*u_0) = sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = (int) i_1, .op = SDFLT_IN_SET, .neg = u_1 != 0, .ival = list_length(p->dim_set_exprs) - 1, .funcid = (Oid) u_2, .collid = (Oid) u_3});
	);
}
SiftStatus sift_pg_plan_get_element_type_25_3(void *p_0, void **p_1, void **p_2, int64 *i_1, int64 *i_2, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Const *c = p_0;
		Oid			elem = get_element_type(c->consttype);
		(*u_0) = elem;
		if (!c->constisnull && OidIsValid(elem)) {
			int			n = 0;
			int16		tl = 0;
			bool		bv = false;
			char		al = 0;
			get_typlenbyvalalign(elem, &tl, &bv, &al);
			deconstruct_array(DatumGetArrayTypeP(c->constvalue), elem, tl, bv, al, (Datum **) p_1, (bool **) p_2, &n);
			(*i_1) = n;
			(*i_2) = tl;
			(*u_1) = bv;
		}
	);
}
SiftStatus sift_pg_plan_datum_is_equal(int64 i_1, uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = datumIsEqual((Datum) (*u_0), (Datum) u_1, u_2 != 0, (int16) i_1)); }
SiftStatus sift_pg_plan_agg_doc_chain(void *p_0, void *p_1, void **p_2, int64 *i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		List	   *path = NIL;
		const Var  *doc = sift_agg_doc_chain(p_0, &path);
		int			att = 0;
		(*u_0) = doc != NULL && list_length(path) <= 1 && sift_agg_json_doc_att(p_1, (const Expr *) doc, &att);
		(*i_1) = att;
		(*p_2) = path != NIL ? strVal(linitial(path)) : NULL;
	);
}
SiftStatus sift_pg_plan_list_make5(void **p_0, int64 i_1, int64 i_2, int64 i_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = list_make5(makeInteger(JQ_LENGTH), makeInteger((int) i_1), makeInteger((int) i_2), makeInteger((int) i_3), makeInteger((int) u_0))); }
SiftStatus sift_pg_plan_memory_context_alloc(void *p_0, void *p_1, int64 *i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Jsonb *jb = memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0);
		(*i_1) = JB_ROOT_COUNT(jb);
		(*u_1) = JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb);
	);
}
SiftStatus sift_pg_plan_direct_function_call1(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) DirectFunctionCall1(jsonb_array_length, PointerGetDatum(memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0)))); }
uint64 sift_pg_plan_read_uintptr_t(void) { return (uintptr_t) CurrentMemoryContext; }
uint64 sift_pg_plan_read_arg(const void *p0) { return (uintptr_t) ((const RelabelType *) p0)->arg; }
uint64 sift_pg_plan_read_clause(const void *p0) { return (uintptr_t) ((const RestrictInfo *) p0)->clause; }
uint64 sift_pg_plan_read_str_val(const void *p0) { return (uintptr_t) strVal(unconstify(void *, p0)); }
uint64 sift_pg_plan_read_es_query_cxt(const void *p0) { return (uintptr_t) ((const EState *) p0)->es_query_cxt; }
uint64 sift_pg_plan_read_func_expr(const void *p0) { return (uint64) (IsA(p0, Var) ? 1 : IsA(p0, Const) ? 2 : IsA(p0, FuncExpr) ? 3 : IsA(p0, OpExpr) ? 4 : IsA(p0, RelabelType) ? 5 : IsA(p0, Param) ? 6 : IsA(p0, NullTest) ? 7 : IsA(p0, BoolExpr) ? 8 : IsA(p0, Aggref) ? 9 : IsA(p0, RestrictInfo) ? 10 : IsA(p0, Query) ? 11 : IsA(p0, SubLink) ? 12 : IsA(p0, JoinExpr) ? 13 : IsA(p0, CustomPath) ? 14 : IsA(p0, IndexPath) ? 15 : 0); }
uint64 sift_pg_plan_read_f64_u64(const void *p0) { return f64_u64(p0 != NULL ? ((const RelOptInfo *) p0)->tuples : cpu_operator_cost); }
uint64 sift_pg_plan_read_f64_u64_1_7(const void *p0) { return f64_u64(p0 != NULL ? seq_page_cost : (double) MAXIMUM_ALIGNOF); }
uint64 sift_pg_plan_read_bms_membership(const void *p0) { return (uint64) (bms_membership((const Bitmapset *) p0) == BMS_MULTIPLE); }
uint64 sift_pg_plan_read_linitial(const void *p0) { return (uint64) (p0 != NULL && IsA(p0, List) && list_length((const List *) p0) > 0 && IsA(linitial((const List *) p0), Const)); }
uint64 sift_pg_plan_read_spec(const void *p0) { return (uint64) (((const SiftAggFuseArm *) p0)->spec != NULL && ((const SiftAggFuseArm *) p0)->spec->marker != NULL); }
uint64 sift_pg_plan_read_planner_rt_fetch(const void *p0, const void *p1) { return (uint64) planner_rt_fetch((Index) (uintptr_t) p1, (PlannerInfo *) p0)->inh; }
uint64 sift_pg_plan_read_col_def_arrlen_head(const void *p0, const void *p1) { return sift_col_def_arrlen_head(&((const SiftColSchema *) p0)->cols[(uintptr_t) p1]); }
uint64 sift_pg_plan_read_keymap_type(const void *p0, const void *p1) { return (uint64) sift_keymap_type(TupleDescAttr(RelationGetDescr((Relation) p0), (int) (uintptr_t) p1 - 1)->atttypid); }
uint64 sift_pg_plan_read_maxalign(void) { return (uint64) (MAXALIGN(sizeof(SiftJoinParDsm))); }
uint64 sift_pg_plan_read_sizeof(void) { return (uint64) (sizeof(SiftAggLeaves)); }
uint64 sift_pg_plan_read_offsetof(void) { return (uint64) (offsetof(SiftAggFuseCohort, arms)); }
uint64 sift_pg_plan_read_sizeof_1_17(void) { return (uint64) (sizeof(SiftCcPolicy)); }
uint64 sift_pg_plan_read_sizeof_1_18(void) { return (uint64) (sizeof(SiftStarDim)); }
uint64 sift_pg_plan_read_sizeof_1_19(void) { return (uint64) (sizeof(SiftDateBin)); }
uint64 sift_pg_plan_read_row_marks(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const Query *q = p0;
	uint64		fl = (q->rowMarks != NIL ? 1ULL : 0ULL) | (q->hasModifyingCTE ? 2ULL : 0ULL) | (q->cteList != NIL ? 4ULL : 0ULL) | (q->hasSubLinks ? 8ULL : 0ULL) | (q->hasWindowFuncs ? 16ULL : 0ULL) | (q->groupingSets != NIL ? 32ULL : 0ULL) | (q->distinctClause != NIL ? 64ULL : 0ULL) | (q->havingQual != NULL ? 128ULL : 0ULL) | (q->setOperations != NULL ? 256ULL : 0ULL) | (q->hasRowSecurity ? 512ULL : 0ULL) | (q->hasAggs ? 1024ULL : 0ULL) | (q->hasDistinctOn ? 2048ULL : 0ULL) | (q->hasTargetSRFs ? 4096ULL : 0ULL) | (q->groupClause != NIL ? 8192ULL : 0ULL) | (XactIsoLevel == XACT_SERIALIZABLE ? 16384ULL : 0ULL) | (sift_enable_agg ? 32768ULL : 0ULL) | (sift_agg_scope ? 65536ULL : 0ULL) | (sift_agg_force ? 131072ULL : 0ULL);
	memcpy(o, (uint64[8]) {q->commandType, fl, (uintptr_t) q->rtable, (uintptr_t) q->targetList, (uintptr_t) q->cteList, (uintptr_t) q->groupClause, (uintptr_t) q->distinctClause, (uintptr_t) (q->jointree ? q->jointree->fromlist : NIL)}, 64);
	return 1;
}
uint64 sift_pg_plan_read_lateral(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const RangeTblEntry *rte = p0;
	uint64		fl = (rte->lateral ? 1U : 0U) | (rte->securityQuals != NIL ? 2U : 0U) | (rte->inh ? 4U : 0U) | (rte->security_barrier ? 8U : 0U) | (rte->tablesample != NULL ? 16U : 0U);
#if PG_VERSION_NUM >= 180000
	if (rte->rtekind == RTE_GROUP)
		fl |= 32U;
#endif
	memcpy(o, (uint64[7]) {rte->rtekind, rte->relid, fl, rte->ctelevelsup, (uintptr_t) (rte->eref && rte->eref->aliasname ? rte->eref->aliasname : ""), (uintptr_t) (rte->rtekind == RTE_CTE ? rte->ctename : NULL), (uintptr_t) rte->subquery}, 56);
	return 1;
}
uint64 sift_pg_plan_read_expr(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {(uintptr_t) ((const TargetEntry *) p0)->expr, (uint64) (int64) ((const TargetEntry *) p0)->resno, ((const TargetEntry *) p0)->resjunk, ((const TargetEntry *) p0)->ressortgroupref, (uintptr_t) (((const TargetEntry *) p0)->resname ? ((const TargetEntry *) p0)->resname : "")}, 40);
	return 1;
}
uint64 sift_pg_plan_read_parse(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {(uintptr_t) (p0 ? ((const PlannerInfo *) p0)->parse : NULL), p0 ? ((const PlannerInfo *) p0)->query_level : 1, p0 ? ((const PlannerInfo *) p0)->simple_rel_array_size : 0, (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->simple_rel_array : NULL), (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->upper_targets[UPPERREL_DISTINCT] : NULL)}, 40);
	return 1;
}
uint64 sift_pg_plan_read_f64_u64_4_4(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[12]) {f64_u64(((const RelOptInfo *) p0)->rows), f64_u64(((const RelOptInfo *) p0)->tuples), f64_u64((double) ((const RelOptInfo *) p0)->pages), f64_u64(((const RelOptInfo *) p0)->allvisfrac), ((const RelOptInfo *) p0)->reltarget ? (uint64) (int64) ((const RelOptInfo *) p0)->reltarget->width : 32, ((const RelOptInfo *) p0)->part_scheme != NULL, (uintptr_t) ((const RelOptInfo *) p0)->cheapest_total_path, (uintptr_t) ((const RelOptInfo *) p0)->baserestrictinfo, (uintptr_t) ((const RelOptInfo *) p0)->pathlist, ((const RelOptInfo *) p0)->reloptkind, ((const RelOptInfo *) p0)->relid, bms_u64(((const RelOptInfo *) p0)->lateral_relids)}, 96);
	return 1;
}
uint64 sift_pg_plan_read_max(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {(uintptr_t) ((const CommonTableExpr *) p0)->ctename, ((const CommonTableExpr *) p0)->cterecursive, ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeAlways ? 1 : ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeNever ? 2 : 0, Max(((const CommonTableExpr *) p0)->cterefcount, 0), (uintptr_t) ((const CommonTableExpr *) p0)->ctequery}, 40);
	return 1;
}
uint64 sift_pg_plan_read_tle_sort_group_ref(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {((const SortGroupClause *) p0)->tleSortGroupRef, ((const SortGroupClause *) p0)->eqop, ((const SortGroupClause *) p0)->sortop, ((const SortGroupClause *) p0)->nulls_first, ((const SortGroupClause *) p0)->hashable}, 40);
	return 1;
}
uint64 sift_pg_plan_read_bms_u64(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {(uintptr_t) ((const RestrictInfo *) p0)->clause, bms_u64(((const RestrictInfo *) p0)->required_relids), ((const RestrictInfo *) p0)->is_pushed_down}, 24);
	return 1;
}
uint64 sift_pg_plan_read_pg_path_disabled_nodes(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[6]) {f64_u64(((const Path *) p0)->rows), (uint64) (int64) ((const Path *) p0)->pathtarget->width, f64_u64(((const Path *) p0)->startup_cost), f64_u64(((const Path *) p0)->total_cost), (uint64) (int64) sift_pg_path_disabled_nodes(p0), ((const Path *) p0)->pathkeys != NIL}, 48);
	return 1;
}
uint64 sift_pg_plan_read_f64_u64_5_0(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	Plan	   *p = (Plan *) p0;
	memcpy(o, (uint64[10]) {(uintptr_t) p->lefttree, (uintptr_t) p->righttree, f64_u64(p->startup_cost), f64_u64(p->plan_rows), p->parallel_safe, IsA(p, Limit) ? 1 : IsA(p, SubqueryScan) ? 2 : IsA(p, Result) ? 3 : IsA(p, Gather) ? 4 : IsA(p, GatherMerge) ? 5 : IsA(p, Append) ? 6 : IsA(p, MergeAppend) ? 7 : IsA(p, CustomScan) ? 8 : IsA(p, Sort) ? 9 : 0, IsA(p, SubqueryScan) ? (uintptr_t) ((SubqueryScan *) p)->subplan : IsA(p, Append) ? (uintptr_t) ((Append *) p)->appendplans : IsA(p, MergeAppend) ? (uintptr_t) ((MergeAppend *) p)->mergeplans : IsA(p, CustomScan) ? (uintptr_t) ((CustomScan *) p)->custom_plans : IsA(p, Sort) ? (uint64) (int64) ((Sort *) p)->numCols : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->sortColIdx : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->sortOperators : 0, IsA(p, Sort) ? (uintptr_t) ((Sort *) p)->collations : 0}, 80);
	return 1;
}
uint64 sift_pg_plan_read_lefttree(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	p->lefttree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_righttree(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	p->righttree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_subplan(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	((SubqueryScan *) p)->subplan = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_plan_tree(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {(uintptr_t) ((PlannedStmt *) p0)->planTree, (uintptr_t) ((PlannedStmt *) p0)->subplans, ((PlannedStmt *) p0)->parallelModeNeeded}, 24);
	return 1;
}
uint64 sift_pg_plan_read_plan_tree_5_5(const void *p0, const void *p1) {
	((PlannedStmt *) p0)->planTree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_group_clause(const void *p0, const void *p1) {
	((Query *) p0)->groupClause = (List *) p1;
	((Query *) p0)->distinctClause = NIL;
	((Query *) p0)->hasAggs = true;
	return 1;
}
uint64 sift_pg_plan_read_plan_disabled(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	double		tot = 0.0;
	o[0] = (uint64) (int64) sift_plan_disabled(p0, &tot);
	o[1] = f64_u64(tot);
	return 1;
}
uint64 sift_pg_plan_read_list_nth_cell(const void *p0, const void *p1, int64 i0) {
	list_nth_cell((List *) p0, (int) (i0 - 10))->ptr_value = (void *) p1;
	return 1;
}
uint64 sift_pg_plan_read_f64_u64_6_0(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AggPlan *p = p0;
	memcpy(o, (uint64[16]) {(uintptr_t) p->root, (uintptr_t) p->rel, (uintptr_t) p->index, (uintptr_t) p->part_leaves, (uintptr_t) p->scan, p->is_table, p->relid, (uintptr_t) p->text, (uint64) (int64) p->spec.key_runs, f64_u64(p->spec.key_share), p->spec.route != NULL, p->spec.route ? f64_u64(p->spec.route->share) : 0, f64_u64(p->rel ? p->rel->tuples : 0.0), f64_u64(p->rel ? p->rel->rows : 0.0), f64_u64(p->elem_rel ? p->elem_rel->tuples : 0.0), p->elem_rel != NULL}, 128);
	return 1;
}
uint64 sift_pg_plan_read_min(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AggPlan *p = p0;
	memcpy(o, (uint64[11]) {p->xseed && p->xseed->unnest, p->xseed ? p->xseed->elem.fn : 0, p->xseed ? (uint64) (int64) p->xseed->elem.group_leaf : (uint64) (int64) -1, p->xseed ? (uint64) (int64) p->xseed->elem.attno : 0, p->rel ? p->rel->relid : 0, p->index ? (uint64) Min(p->index->ncolumns, INDEX_MAX_KEYS) : 0, (uintptr_t) (p->index ? p->index->indexkeys : NULL), (uint64) (int64) p->sch.natts, (uintptr_t) p->leaves.first, (uintptr_t) p->leaves.schema, p->why}, 88);
	return 1;
}
uint64 sift_pg_plan_read_batch_ok(const void *p0) {
	((AggPlan *) p0)->batch_ok = true;
	return 1;
}
uint64 sift_pg_plan_read_agg_two_input_states(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const PlanState *ps = p0;
	const CustomScan *cs = IsA(ps->plan, CustomScan) ? (const CustomScan *) ps->plan : NULL;
	memcpy(o, (uint64[4]) {cs && cs->methods == &sift_agg_two_plan_methods, (uintptr_t) (cs && cs->methods == &sift_agg_two_plan_methods ? sift_agg_two_input_states((const CustomScanState *) ps) : NULL), cs && sift_is_agg_scan(cs), (uintptr_t) (IsA(ps, CteScanState) ? ((const CteScanState *) ps)->cteplanstate : NULL)}, 32);
	return 1;
}
uint64 sift_pg_plan_read_table(const void *p0, const void *p1) {
	const SiftAggRel *rel = p0;
	if (rel->table != NULL || rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->array_length)
		return 0;
	*(SiftAggLeaves *) p1 = (SiftAggLeaves) {.schema = rel->colrel->schema, .first = rel->colrel->first, .nleaves = rel->colrel->nleaves, .json = rel->colrel->json};
	return 1;
}
uint64 sift_pg_plan_read_spec_6_5(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[9]) {((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel, ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel, (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys, ((const ScopeShow *) p0)->spec->once, ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const, (uintptr_t) ((const ScopeShow *) p0)->fallback}, 72);
	return 1;
}
uint64 sift_pg_plan_read_spec_6_6(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[9]) {((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel, ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel, (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys, ((const ScopeShow *) p0)->spec->once, ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const, (uintptr_t) ((const ScopeShow *) p0)->fallback}, 72);
	return 1;
}
uint64 sift_pg_plan_read_spec_6_7(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[9]) {((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel, ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel, (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys, ((const ScopeShow *) p0)->spec->once, ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const, (uintptr_t) ((const ScopeShow *) p0)->fallback}, 72);
	return 1;
}
uint64 sift_pg_plan_read_agg_part_prune_at_start(const void *p0) {
	const AggPlan *p = p0;
	return sift_agg_part_prune_at_start(&p->spec);
}
uint64 sift_pg_plan_read_heap_vet_rows(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const SiftAggScanStats *st = p0;
	memcpy(o, (uint64[8]) {st->heap_vet_rows, st->heap_vet_blocks, st->heap_rows_dead, (uintptr_t) st->heap_vet_why, st->heap_reread_rows, st->grans, st->grans_pruned_zone, st->grans_pruned_skip}, 64);
	return 1;
}
uint64 sift_pg_plan_read_agg_key_bin(const void *p0, const void *p1, int64 i0) {
	uint64 *o = (uint64 *) p1;
	const SiftAggBin *b = sift_agg_key_bin(p0, (int) (i0 - 10));
	if (b == NULL)
		return 0;
	memcpy(o, (uint64[3]) {(uint64) (int64) b->status, (uint64) b->origin, sift_calendar_stride_ok(b->stride_us)}, 24);
	return 1;
}
uint64 sift_pg_plan_read_agg_spec_part_oid(const void *p0, const void *p1, int64 i0) {
	const AggPlan *p = p0;
	Oid			oid = sift_agg_spec_part_oid(&p->spec, (int) i0);
	IndexOptInfo *ix = NULL;
	foreach_ptr(IndexOptInfo, cand, ((const RelOptInfo *) p1)->indexlist)
		if (cand->indexoid == oid)
			ix = cand;
	return ((uint64) oid << 32) | (sift_agg_spec_part_is_table(&p->spec, (int) i0) ? 1U : 0U) | (ix && ix->indexprs != NIL ? 2U : 0U) | (ix && ix->indpred != NIL ? 4U : 0U) | (ix ? ((uint64) ix->ncolumns << 8) | ((uint64) ix->nkeycolumns << 16) : 0);
}
uint64 sift_pg_plan_read_agg_spec_part_oid_7_1000(const void *p0, int64 i0) { return ((uint64) sift_agg_spec_part_oid(p0, (int) (i0 - 1000)) << 1) | (sift_agg_spec_part_is_table(p0, (int) (i0 - 1000)) ? 1U : 0U); }
uint64 sift_pg_plan_read_foreach_ptr(const void *p0, const void *p1, int64 i0) {
	foreach_ptr(IndexOptInfo, ix, ((const RelOptInfo *) p0)->indexlist)
			if (ix->indexoid == (Oid) (uintptr_t) p1)
				return (uint64) (int64) ix->indexkeys[i0];
		return 0;
}
