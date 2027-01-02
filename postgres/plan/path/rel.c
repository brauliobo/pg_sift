/* check-memory: allow-allocs planner/keymap/cohort leaf allocations follow query/plan lifetime */
#include "postgres.h"
#include "utils/sortsupport.h"
#include "utils/typcache.h"
#include <math.h>
#include "access/table.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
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
#include "agg/gen/gen.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "postgres/pg_plan_calls.h"
#include "postgres/pg_exec_group.h"
#include "executor/spi.h"
#include "table/f1/ffi.h"
#include "postgres/callbacks/plan.h"
extern const struct {
	void (*sift_agg_drop_unused_laterals)(Query *q);
	void (*sift_agg_plain_grouping_sets)(Query *q);
	bool (*sift_agg_prune_grouping_sets)(Query *q);
	SiftJoinOrigins * (*sift_cte_mark_join_origins)(Query *query);
	void (*sift_cte_probe_once_end)(bool opened_before);
	bool (*sift_cte_probe_once_open)(void);
	void (*sift_cte_restore_join_origins)(PlannedStmt *stmt, const SiftJoinOrigins *origins);
} sift_fn_tbl_5_exports;
#define sift_agg_drop_unused_laterals (sift_fn_tbl_5_exports.sift_agg_drop_unused_laterals)
#define sift_agg_plain_grouping_sets (sift_fn_tbl_5_exports.sift_agg_plain_grouping_sets)
#define sift_agg_prune_grouping_sets (sift_fn_tbl_5_exports.sift_agg_prune_grouping_sets)
#define sift_cte_mark_join_origins (sift_fn_tbl_5_exports.sift_cte_mark_join_origins)
#define sift_cte_probe_once_end (sift_fn_tbl_5_exports.sift_cte_probe_once_end)
#define sift_cte_probe_once_open (sift_fn_tbl_5_exports.sift_cte_probe_once_open)
#define sift_cte_restore_join_origins (sift_fn_tbl_5_exports.sift_cte_restore_join_origins)
typedef struct PlanHookCtx {
	SIFT_PLANNER_SAVED;
} PlanHookCtx;
typedef struct FuseRegSlot {
	MemoryContextCallback cb;
	void	   *estate;
	SiftAggFuseReg reg;
} FuseRegSlot;
planner_hook_type cte_prev_planner_hook;
#define sift_rs_plan_statement ((void *(*)(void *parse, void *pctx)) sift_vtbl_agg_plan_host_pg[357])
#define sift_rs_plan_length_vars_node ((void *(*)(void *node, void *plan)) sift_vtbl_agg_plan_host_pg[356])
#define sift_rs_plan_grain_walker_node ((bool (*)(void *node, void *ctx)) sift_vtbl_agg_plan_host_pg[354])
#define sift_rs_plan_distinct_walker_node ((bool (*)(void *node, void *ctx)) sift_vtbl_agg_plan_host_pg[351])
#define sift_rs_plan_fuse_visit_deps_node ((bool (*)(void *ps, void *ctx)) sift_vtbl_agg_plan_host_pg[353])
#define sift_rs_plan_fuse_reg_gone ((void (*)(void *estate)) sift_vtbl_agg_plan_host_pg[352])
#define sift_rs_plan_jpar_guard_exit ((void (*)(void)) sift_vtbl_agg_plan_host_pg[355])
#ifdef SIFT_TESTING
#define sift_rs_star_dict_hash_bytes ((uint64 (*)(bool reset)) sift_vtbl_agg_plan_host_pg[361])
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
static Node *plan_length_vars_cb(Node *n, void *ctx) { return (Node *) sift_rs_plan_length_vars_node(n, ctx); }
static bool plan_grain_walker_cb(Node *n, void *ctx) { return sift_rs_plan_grain_walker_node(n, ctx); }
static bool plan_distinct_walker_cb(Node *n, void *ctx) { return sift_rs_plan_distinct_walker_node(n, ctx); }
static bool plan_fuse_deps_cb(PlanState *ps, void *ctx) { return sift_rs_plan_fuse_visit_deps_node(ps, ctx); }
static void plan_fuse_reg_gone_cb(void *arg) { sift_rs_plan_fuse_reg_gone(((FuseRegSlot *) arg)->estate); }
static void plan_jpar_guard_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { sift_rs_plan_jpar_guard_exit(); }
extern void sift_ap_plan_cache_begin(void);
extern void sift_ap_plan_cache_end(void);
static PlannedStmt *agg_planner(SIFT_PLANNER_PARAMS) {
	const bool	col_plan = sift_col_plan_begin();
	const bool	probing = sift_cte_probe_once_open();
	PlanHookCtx pctx = {SIFT_PLANNER_SAVE};
	PlannedStmt *stmt;
	PG_TRY(); {
		if (col_plan) {
			sift_ap_plan_cache_begin();
			agg_refusals_begin();
		}
		stmt = (PlannedStmt *) sift_rs_plan_statement(parse, &pctx);
		if (cte_runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	} PG_FINALLY(); {
		if (col_plan)
			sift_ap_plan_cache_end();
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
PGDLLEXPORT Datum sift_test_star_dict_hash_bytes(PG_FUNCTION_ARGS) { PG_RETURN_INT64((int64) sift_rs_star_dict_hash_bytes(PG_GETARG_BOOL(0))); }
#endif
#include "postgres/ffi.h"
#include "postgres/callbacks/plan.h"
SiftStatus sift_pg_plan_agg_star_fit_raw_push(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u_0) = sift_agg_star_fit_raw_push(p_0, p_1, (int) i_1, *(const SiftStarPush *) p_2, p_3));
}
SiftStatus sift_pg_plan_agg_star_fit_push(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = sift_agg_star_fit_push(p_0, p_1, (int) i_1, p_2)); }
SiftStatus sift_pg_plan_expression_tree_mutator(void *p_0, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) ((void *) expression_tree_mutator(p_0, plan_length_vars_cb, p_2))); }
SiftStatus sift_pg_plan_agg_unnest_array_rte(void *p_0, void *p_1, void *p_2, int64 *i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_agg_unnest_array_rte(p_0, p_1);
		(*u_0) = exprType(p_0);
		(*i_1) = ((const RangeTblFunction *) p_2)->funccolcount;
	); }
SiftStatus sift_pg_plan_agg_numeric_nan(void *p_0, void **p_1, void **p_2, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftVec *v = p_0;
		Datum		d = u_1 != 0 ? sift_agg_numeric_nan() : (v->type == SVEC_DATUM ? ((const Datum *) v->data)[u_0] : sift_agg_native_datum(v, (uint16) u_0, NUMERICOID, v->scale));
		bytea	   *w = sift_distinct_numeric_wire(d);
		(*p_1) = w;
		(*p_2) = VARDATA(w);
		(*u_2) = VARSIZE(w) - VARHDRSZ;
	); }
SiftStatus sift_pg_plan_date_to_ts(int64 i_0, int64 *i_1, int64 *i_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(int ovf = 0;
	DateADT d = (DateADT) i_0;
				  int64 tz = (*u_0) == 0   ? (date2j((int) i_0, 1, 1) - POSTGRES_EPOCH_JDATE)
							 : (*u_0) == 1 ? sift_date_to_ts(d, &ovf)
										   : sift_date_to_tz(d, &ovf);
				  (*i_1) = tz;
				  (*i_2) = ovf;
				  if ((*u_0) == 3)(*u_0) =
					  (ovf == 0 && !TIMESTAMP_NOT_FINITE(tz) && tz > MIN_TIMESTAMP + USECS_PER_DAY &&
					   DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz))) == d &&
					   DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(tz - 1))) < d);
	); }
SiftStatus sift_pg_plan_datum_get_timestamp(int64 *i_0, int64 *i_1, int64 i_2, int64 i_3, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval step = {.time = i_3, .day = (int32) i_2, .month = (int32) (*i_1)};
		if (u_3 == 0)(*i_1) =
			u_0 == F_DATE_TRUNC_TEXT_TIMESTAMP
				? DatumGetTimestamp(DirectFunctionCall2(timestamp_trunc, (Datum) u_1, TimestampGetDatum((*i_0))))
			: u_0 == F_DATE_TRUNC_TEXT_TIMESTAMPTZ
				? DatumGetTimestampTz(
					  DirectFunctionCall2(timestamptz_trunc, (Datum) u_1, TimestampTzGetDatum((*i_0))))
				: DatumGetTimestampTz(DirectFunctionCall3(timestamptz_trunc_zone, (Datum) u_1,
														  TimestampTzGetDatum((*i_0)), (Datum) u_2));
		else(*i_0) = u_0 == F_DATE_TRUNC_TEXT_TIMESTAMP
						 ? DatumGetTimestamp(DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum((*i_0)),
																 IntervalPGetDatum(&step)))
					 : u_0 == F_DATE_TRUNC_TEXT_TIMESTAMPTZ
						 ? DatumGetTimestampTz(DirectFunctionCall2(
							   timestamptz_pl_interval, TimestampTzGetDatum((*i_0)), IntervalPGetDatum(&step)))
						 : DatumGetTimestampTz(DirectFunctionCall3(timestamptz_pl_interval_at_zone,
																   TimestampTzGetDatum((*i_0)),
																   IntervalPGetDatum(&step), (Datum) u_1));
	); }
SiftStatus sift_pg_plan_get_negator(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = get_negator((Oid) (*u_0))); }
SiftStatus sift_pg_plan_lookup_type_cache(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = lookup_type_cache((Oid) (*u_0), TYPECACHE_BTREE_OPFAMILY)->btree_opf); }
SiftStatus sift_pg_plan_limit(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) sift_limit(star_join_parts, STAR_MAX_PARTS)); }
SiftStatus sift_pg_plan_contain_volatile_functions(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*u_0) = (uint64) (uintptr_t) ((contain_volatile_functions(p_0) || contain_subplans(p_0) ||
										agg_node_may_raise(p_0) || exprType(p_0) != BOOLOID)
										   ? NIL
										   : pull_var_clause(p_0, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS |
																	  PVC_RECURSE_PLACEHOLDERS)));
}
SiftStatus sift_pg_plan_datum_get_cstring(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) (*u_0)))); }
SiftStatus sift_pg_plan_text_datum_get_cstring(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (uintptr_t) TextDatumGetCString((Datum) (*u_0))); }
SiftStatus sift_pg_plan_text_datum_get_cstring_7_0(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		char	   *str = TextDatumGetCString((Datum) u_0);
		(*p_0) = downcase_truncate_identifier(str, strlen(str), false);
	); }
SiftStatus sift_pg_plan_datum_get_interval_p(int64 *i_1, int64 *i_2, int64 *i_3, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Interval *iv = DatumGetIntervalP((Datum) u_0);
		(*u_1) = !INTERVAL_NOT_FINITE(iv);
		(*i_1) = iv->month;
		(*i_2) = iv->day;
		(*i_3) = iv->time;
	); }
SiftStatus sift_pg_plan_xtime_bound(int64 *i_1, int64 *i_2, int64 *i_3, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			strat = (int) (*i_1);
		int64		k = 0;
		(*i_2) = xtime_bound((Oid) u_0, (Oid) u_1, (Datum) u_2, &strat, &k);
		(*i_1) = strat;
		(*i_3) = k;
	); }
SiftStatus sift_pg_plan_datum_get_float8(uint64 *u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		double		v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, (Datum) (*u_0)));
		(*u_1) = f64_u64(v);
		(*u_0) = isfinite(v) && DatumGetBool(DirectFunctionCall2(numeric_eq, (Datum) (*u_0), DirectFunctionCall1(float8_numeric, Float8GetDatum(v))));
	); }
SiftStatus sift_pg_plan_barrier_attach(void *p_0, int64 *i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;
		(*i_1) = BarrierAttach(&dsm->build_barrier);
	); }
SiftStatus sift_pg_plan_barrier_detach(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;
		BarrierDetach(&dsm->build_barrier);
	); }
SiftStatus sift_pg_plan_barrier_arrive_and_wait(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftJoinParDsm *dsm = p_0;
		BarrierArriveAndWait(&dsm->build_barrier, (uint32) u_0);
	); }
SiftStatus sift_pg_plan_shm_register_before_exit(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_shm_register_before_exit(plan_jpar_guard_exit_cb, 0)); }
SiftStatus sift_pg_plan_sift_jpar_build_fn(void *p_0, void *p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool		ok = u_0 != 0;
		{
			((SiftJparBuildFn) p_0) (p_1, ok, &ok);
			(*u_1) = ok;
		}
	); }
SiftStatus sift_pg_plan_agg_type_native(int64 *i_1, uint64 u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			bool		nat = sift_agg_type_native((Oid) u_0);
			(*u_1) = nat;
			(*u_2) = !nat && get_typbyval((Oid) u_0);
			(*u_3) = (uint32) sift_agg_class((Oid) u_0);
			(*i_1) = nat ? 0 : get_typlen((Oid) u_0);
		}
	); }
SiftStatus sift_pg_plan_distinct_numeric_wire(void **p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;
		{
			bytea	   *w = sift_distinct_numeric_wire(v);
			(*p_1) = VARDATA(w);
			(*u_1) = VARSIZE(w) - VARHDRSZ;
		}
	); }
SiftStatus sift_pg_plan_pg_detoast_datum(void **p_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;
		{
			struct varlena *t = pg_detoast_datum((struct varlena *) DatumGetPointer(v));
			(*p_1) = t;
			(*u_1) = VARSIZE(t);
		}
	); }
SiftStatus sift_pg_plan_datum_get_uuidp(void **p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;
		(*p_1) = DatumGetUUIDP(v)->data;
	); }
SiftStatus sift_pg_plan_int_key_9_7(void *p_0, int64 *i_1, int64 *i_2, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum		v = (Datum) u_0;
		bool		isnull = false;
		{
			RangeBound	lo, hi;
			range_deserialize(p_0, DatumGetRangeTypeP(v), &lo, &hi, &isnull);
			(*u_2) = (isnull ? 1U : 0U) | (lo.infinite ? 2U : 0U) | (lo.inclusive ? 4U : 0U) |
					 (hi.infinite ? 8U : 0U) | (hi.inclusive ? 16U : 0U);
			(*i_1) = lo.infinite ? 0 : sift_int_key((Oid) u_1, lo.val);
			(*i_2) = hi.infinite ? 0 : sift_int_key((Oid) u_1, hi.val);
		}
	); }
SiftStatus sift_pg_plan_conn_integer_type(uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(Oid t = (Oid) u_0, c = (Oid) u_1;
	bool dom = getBaseType(t) != t;
				  (*u_2) =
					  (dom ? 1U : 0U) |
					  ((!sift_conn_integer_type(t) && t != BPCHAROID && !dom && !sift_keymap_type(t) &&
						strcmp(format_type_be(t), "citext") == 0)
						   ? 2U
						   : 0U) |
					  ((t != UUIDOID && sift_keymap_type(t) && OidIsValid(c) && !get_collation_isdeterministic(c))
						   ? 4U
						   : 0U);
	); }
SiftStatus sift_pg_plan_scan_key_entry_initialize(void *p_0, int64 i_1, uint64 u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(ScanKeyEntryInitialize(p_0, 0, (AttrNumber) i_1, BTEqualStrategyNumber, InvalidOid, (Oid) u_0,
										 (RegProcedure) u_1, (Datum) u_2));
}
SiftStatus sift_pg_plan_keystore_find(void *p_0, void **p_1, void **p_2, int64 i_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	rel = p_0;
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) i_1 - 1);
		(*u_1) = att->atttypid;
		(*u_2) = att->attcollation;
		(*p_1) = NameStr(att->attname);
		(*p_2) = RelationGetRelationName(rel);
		(*u_0) = u_3 != 0 ? sift_keystore_find(rel, (AttrNumber) i_1) : InvalidOid;
	); }
SiftStatus sift_pg_plan_sift_damage_other_data(void *p_0, int64 i_1, uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((Oid) u_0 == UUIDOID) {
			if (u_1 != UUID_LEN)
				SIFT_DAMAGE_OTHER_DATA(errmsg("the scope key store of a uuid column holds code %lld of %u bytes", (long long) i_1, (uint32) u_1));
			pg_uuid_t  *u = palloc(UUID_LEN);
			memcpy(u->data, p_0, UUID_LEN);
			(*u_2) = (uint64) UUIDPGetDatum(u);
		} else
			(*u_2) = (uint64) PointerGetDatum(cstring_to_text_with_len(p_0, (int) u_1));
	); }
SiftStatus sift_pg_plan_scope_relation(void *p_0, void *p_1, void *p_2, void **p_3, int64 i_1, int64 *i_2, int64 *i_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	r = NULL;
		AttrNumber	m = 0, k = 0;
		sift_scope_relation(p_0, p_1, ((SiftScopeSpecs *) p_2)->s[i_1], &r, &m, &k);
		(*p_3) = r;
		(*i_2) = m;
		(*i_3) = k;
	); }
SiftStatus sift_pg_plan_cte_plan_root(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_query(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1))); }
SiftStatus sift_pg_plan_cte_plan_dimension_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_7, void *p_8, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*u_0) = (uintptr_t) cte_plan_dimension_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1),
															p_2, p_3, (*u_0) != 0, p_4, p_5, p_7, p_8));
}
SiftStatus sift_pg_plan_cte_plan_union_buckets_alternative(void *p_0, void *p_1, void *p_3, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_union_buckets_alternative(
					  SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_3));
}
SiftStatus sift_pg_plan_cte_plan_plain_in(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_6, uint64 *u_0, uint64 u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_plain_in(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1),
														 p_2, p_3, p_4, p_6, (*u_0) != 0, u_1 != 0));
}
SiftStatus sift_pg_plan_cte_plan_cte_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_8, void *p_9, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*u_0) = (uintptr_t) cte_plan_cte_alternative(SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2,
													  p_3, p_4, p_5, p_6, p_8, p_9, (Query *) (uintptr_t) (*u_0)));
}
SiftStatus sift_pg_plan_cte_plan_lateral_share_alternative(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_9, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u_0) = (uintptr_t) cte_plan_lateral_share_alternative(
					  SIFT_PLANNER_REPLAY((PlanHookCtx *) p_0, (Query *) p_1), p_2, p_3, p_4, p_5, p_6, p_7, p_9,
					  (const PlannedStmt *) (uintptr_t) (*u_0)));
}
SiftStatus sift_pg_plan_cte_scan_memo_table(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) sift_cte_scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead))); }
SiftStatus sift_pg_plan_json_build_object_swap(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_json_build_object_swap(p_0)); }
SiftStatus sift_pg_plan_cte_discover_scans(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cte_discover_scans(p_0, p_1)); }
SiftStatus sift_pg_plan_sift_plan_count(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_PLAN_COUNT(lateral_copies)); }
SiftStatus sift_pg_plan_agg_top_attno_of(void *p_0, void *p_1, int64 *i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*i_1) = sift_agg_top_attno_of(p->root, p_1, p->rel->relid, (AttrNumber) (*i_1));
	); }
SiftStatus sift_pg_plan_agg_spec_of_source(void *p_0, void *p_1, void *p_2, int64 i_1, int64 i_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			RelOptInfo *leaf = p_1;
			int			k = (int) i_1, kind = (int) i_2;
			double		groups = u64_f64(u_0);
			SiftRsPartLeafPrice *out = p_2;
			SiftAggSpec spec = *sift_agg_spec_of_source(&p->spec, k), alone = spec;
			SiftAggPart part = sift_agg_spec_part(&p->spec, k);
			SiftAggRelSource src = {.reloid = part.relid, .is_table = part.is_table};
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
	); }
SiftStatus sift_pg_plan_agg_part_prune_start_share(void *p_0, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*u_0) = f64_u64(sift_agg_part_prune_start_share(p->root, &p->spec, (int) i_1));
	); }
SiftStatus sift_pg_plan_agg_agg_price(void *p_0, void **p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			AggPlan    *mp = p_0;
			if (mp->scan == NULL)
				mp->scan = palloc0(sizeof(SiftAggAggPrice));
			if (u_0 != 0)
				*(SiftAggAggPrice *) mp->scan = sift_agg_agg_price(mp->root, mp->rel, mp->index, &mp->spec);
			(*p_1) = (void *) mp->scan;
		}
	); }
SiftStatus sift_pg_plan_agg_scope_plan_route_share(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		(*u_0) = f64_u64(sift_agg_scope_plan_route_share(p, u64_f64((*u_0))));
	); }
SiftStatus sift_pg_plan_agg_rows_source_scan_price(void *p_0, uint64 *u_0, uint64 *u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }
SiftStatus sift_pg_plan_agg_text_cost(void *p_0, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const AggPlan *p = p_0;
		{
			double		touch = 1.0;
			(*u_1) = f64_u64(sift_agg_text_cost(p->root, p->rel, p->text, p->text_quals, p->text_queries, &touch));
			(*u_0) = f64_u64(touch);
		}
	); }
SiftStatus sift_pg_plan_strip_disable_cost(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = f64_u64(sift_strip_disable_cost(sift_agg_dim_cost(NULL, p_0, NULL)))); }
SiftStatus sift_pg_plan_get_tle_by_resno(void *p_0, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const TargetEntry *tle = get_tle_by_resno(((const Plan *) p_0)->targetlist, (AttrNumber) i_1);
		int16		len = 0;
		bool		byval = false;
		(*u_0) = 0;
		if (tle != NULL) {
			get_typlenbyval(exprType((Node *) tle->expr), &len, &byval);
			(*u_0) = !(len == -2 || (byval && (len < 1 || len > (int16) sizeof(Datum))));
		}
	); }
SiftStatus sift_pg_plan_prepare_sort_support_ordering(uint64 u_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SortSupportData ssup = {.ssup_cxt = CurrentMemoryContext, .ssup_collation = (Oid) u_1};
		PrepareSortSupportFromOrderingOp((Oid) u_0, &ssup);
		(*u_2) = (ssup.comparator == ssup_datum_signed_cmp || ssup.comparator == ssup_datum_int32_cmp || ssup.comparator == ssup_datum_unsigned_cmp);
	); }
SiftStatus sift_pg_plan_make_node(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Sort *srt = p_0;
		Plan *child = srt->plan.lefttree;
		CustomScan *cs = makeNode(CustomScan);
		List *att = NIL, *op_l = NIL, *coll = NIL, *nf = NIL;
		int resno = 1;
		for (int i = 0; i < srt->numCols; i++) {
			att = lappend_int(att, srt->sortColIdx[i]);
			op_l = lappend_oid(op_l, srt->sortOperators[i]);
			coll = lappend_oid(coll, srt->collations[i]);
			nf = lappend_int(nf, srt->nullsFirst[i]);
		} cs->scan.plan = (Plan){.type = T_CustomScan,
								 .startup_cost = srt->plan.startup_cost,
								 .total_cost = srt->plan.total_cost,
								 .plan_rows = srt->plan.plan_rows,
								 .plan_width = srt->plan.plan_width,
								 .parallel_safe = srt->plan.parallel_safe,
								 .plan_node_id = srt->plan.plan_node_id,
								 .initPlan = srt->plan.initPlan,
								 .extParam = srt->plan.extParam,
								 .allParam = srt->plan.allParam,
								 .lefttree = child};
		cs->flags = CUSTOMPATH_SUPPORT_BACKWARD_SCAN | CUSTOMPATH_SUPPORT_MARK_RESTORE;
		foreach_node(TargetEntry, ctle, child->targetlist) {
			const Node *e = (Node *) ctle->expr;
			const TargetEntry *tle = get_tle_by_resno(srt->plan.targetlist, resno);
			TargetEntry *t = makeTargetEntry((Expr *) makeVar(INDEX_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, (tle ? tle : ctle)->resname, (tle ? tle : ctle)->resjunk);
			t->ressortgroupref = (tle ? tle : ctle)->ressortgroupref;
			cs->scan.plan.targetlist = lappend(cs->scan.plan.targetlist, t);
			cs->custom_scan_tlist = lappend(cs->custom_scan_tlist, makeTargetEntry((Expr *) makeVar(OUTER_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, (tle ? tle : ctle)->resname, (tle ? tle : ctle)->resjunk));
			resno++;
		} cs->custom_private = list_make4(att, op_l, coll, nf);
		cs->methods = &sift_agg_rank_plan_methods;
		(*p_1) = &cs->scan.plan;
	); }
SiftStatus sift_pg_plan_expression_tree_walker(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = expression_tree_walker(p_0, plan_grain_walker_cb, p_1)); }
SiftStatus sift_pg_plan_expression_tree_walker_23_1(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = expression_tree_walker(p_0, plan_distinct_walker_cb, p_1)); }
SiftStatus sift_pg_plan_query_tree_walker(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = query_tree_walker(p_0, plan_distinct_walker_cb, p_1, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES)); }
SiftStatus sift_pg_plan_check_stack_depth(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (check_stack_depth(), planstate_tree_walker(p_0, plan_fuse_deps_cb, p_1))); }
SiftStatus sift_pg_plan_agg_source_open(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void **p_5, void **p_6, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }
SiftStatus sift_pg_plan_memory_context_alloc_zero(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		EState	   *es = p_0;
		FuseRegSlot *sl = MemoryContextAllocZero(es->es_query_cxt, sizeof(FuseRegSlot));
		sl->estate = es;
		sl->cb = (MemoryContextCallback) {.func = plan_fuse_reg_gone_cb, .arg = sl};
		MemoryContextRegisterResetCallback(es->es_query_cxt, &sl->cb);
		(*p_1) = &sl->reg;
	); }
SiftStatus sift_pg_plan_memory_context_switch_to_24_1(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(((EState *) p_0)->es_query_cxt);
		((SiftAggFuseReg *) p_1)->arms = lappend(((SiftAggFuseReg *) p_1)->arms, p_2);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus sift_pg_plan_may_union(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (((const SiftAggFuseArm *) p_0)->may_union == NULL || ((const SiftAggFuseArm *) p_0)->may_union(p_0, p_1))); }
SiftStatus sift_pg_plan_arm_mask(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftAggFuseOps *) p_0)->arm_mask(p_1, (int) i_1, p_2, p_3)); }
SiftStatus sift_pg_plan_psprintf(void *p_0, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) psprintf("%s (%s)", RelationGetRelationName((Relation) p_0), (const char *) p_2)); }
SiftStatus sift_pg_plan_deparse_expression(void *p_0, void *p_1, void *p_2, const List *p_4, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) deparse_expression(
					  p_0,
					  set_deparse_context_plan(((ExplainState *) p_1)->deparse_cxt, ((PlanState *) p_2)->plan, list_copy(p_4)),
					  ((ExplainState *) p_1)->verbose, false));
}
SiftStatus sift_pg_plan_consume(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftAggFuseOps *) p_0)->consume(p_1, (int) i_1, p_2, (uint16) u_0)); }
SiftStatus sift_pg_plan_agg_explain_heap_checks(void *p_0, const uint64 *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_explain_heap_checks(p_0, u_0, u_1, p_1)); }
SiftStatus sift_pg_plan_agg_doc_chain(void *p_0, void *p_1, void **p_2, int64 *i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		List	   *path = NIL;
		const Var  *doc = sift_agg_doc_chain(p_0, &path);
		int			att = 0;
		(*u_0) = doc != NULL && list_length(path) <= 1 && sift_agg_json_doc_att(p_1, (const Expr *) doc, &att);
		(*i_1) = att;
		(*p_2) = path != NIL ? strVal(linitial(path)) : NULL;
	); }
SiftStatus sift_pg_plan_list_make5(void **p_0, int64 i_1, int64 i_2, int64 i_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = list_make5(makeInteger(JQ_LENGTH), makeInteger((int) i_1), makeInteger((int) i_2),
									  makeInteger((int) i_3), makeInteger((int) u_0)));
}
uint64 sift_pg_plan_read_plan_disabled(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	double		tot = 0.0;
	o[0] = (uint64) (int64) sift_plan_disabled(p0, &tot);
	o[1] = f64_u64(tot);
	return 1;
}
uint64 sift_pg_plan_read_f64_u64_6_0(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AggPlan *p = p0;
	memcpy(o,
		   (uint64[16]){(uintptr_t) p->root, (uintptr_t) p->rel, (uintptr_t) p->index, (uintptr_t) p->part_leaves,
						(uintptr_t) p->scan, p->is_table, p->relid, (uintptr_t) p->text,
						(uint64) (int64) p->spec.key_runs, f64_u64(p->spec.key_share), p->spec.route != NULL,
						p->spec.route ? f64_u64(p->spec.route->share) : 0, f64_u64(p->rel ? p->rel->tuples : 0.0),
						f64_u64(p->rel ? p->rel->rows : 0.0), f64_u64(p->elem_rel ? p->elem_rel->tuples : 0.0),
						p->elem_rel != NULL},
		   128);
	return 1;
}
SiftStatus sift_ile_json(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			if (arg0 == 2 || (arg0 == 3 && arg2 == 4) || arg0 == 9) {
				SiftStoreSchema sc = {0};
				if (arg0 == 2) {
					SiftAggRel rel = sift_agg_plan_rel(P(AggPlan, arg1));
					List *path = NIL;
					{
						out[0] =
							((rel.numeric_paths = true),
							 (sift_agg_json_read(&rel, P(Expr, arg2), P(SiftAggCol, arg3)) ||
							  sift_agg_json_map_member(&rel, P(Expr, arg2), P(SiftAggCol, arg3), &path)));
						goto done;
					}
				}
				if (arg0 == 3) {
					bool ok = P(const SiftStoreOps, arg1)->schema != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->paths_exact != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->float8_paths_bounded != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->recordset_exact != NULL &&
							  P(const SiftStoreOps, arg1)->schema((Oid)arg3, false, &sc) && sc.leaves != NULL;
					{
						out[0] = (p2(out, ok, U(sc.leaves)));
						goto done;
					}
				}
				AggPlan *p = P(AggPlan, arg1);
				const SiftAggRelSource *s = P(const SiftAggRelSource, arg2);
				{
					out[0] = ((p->relid = s->reloid), (p->index = s->ix), (p->tab_att = s->part_att),
							  (s->is_table ? sift_agg_plan_table(p, s->reloid)
							   : !sift_agg_index_owned(s->ix)
								   ? 0
								   : (sift_agg_plan_index(p, P(RelationData, arg3)), p->ops != NULL)));
					goto done;
				}
			} {
				out[0] =
					(arg0 == 0 ? p8(out, U(P(const AggPlan, arg1)->root), U(P(const AggPlan, arg1)->rel),
									U(P(const AggPlan, arg1)->pg_input), P(const AggPlan, arg1)->relid,
									U(P(const AggPlan, arg1)->index), U(P(const AggPlan, arg1)->ops),
									(uint64)P(const AggPlan, arg1)->is_table |
										((uint64)(P(const AggPlan, arg1)->ops != NULL && P(const AggPlan, arg1)->ops->jsonb != NULL && P(const AggPlan, arg1)->ops->jsonb->paths_exact != NULL) << 1) |
										((uint64)(P(const AggPlan, arg1)->ops != NULL && P(const AggPlan, arg1)->ops->jsonb != NULL && P(const AggPlan, arg1)->ops->jsonb->recordset_exact != NULL) << 2),
									U(P(const AggPlan, arg1)->leaves.schema))
					 : arg0 == 1
						 ? p4(out, U(&P(const AggPlan, arg1)->spec), U(P(const AggPlan, arg1)->spec.ext),
							  U(P(const AggPlan, arg1)->xseed), U(P(const AggPlan, arg1)->test_dims))
					 : arg0 == 3
						 ? (arg2 == 0 ? P(const SiftStoreOps, arg1)
											->jsonb->paths_exact(P(RelationData, arg3), arg4 != 0, P(const Bitmapset, arg5))
							: arg2 == 1
								? P(const SiftStoreOps, arg1)
									  ->jsonb->float8_paths_bounded(P(RelationData, arg3), arg4 != 0, P(const Bitmapset, arg5), U64F(arg6))
							: arg2 == 2 ? P(const SiftStoreOps, arg1)
											  ->jsonb->recordset_exact(P(RelationData, arg3), arg4 != 0, (int)arg5, P(const Bitmapset, arg6))
										: (P(const SiftStoreOps, arg1)->jsonb->path_declared != NULL &&
										   P(const SiftStoreOps, arg1)
											   ->jsonb->path_declared((Oid)arg3, false, (int)arg4,
																	  P(const List, arg5))))
					 : arg0 == 4 ? U(sift_agg_member_path(P(const SiftAggSpec, arg1), (int)arg2))
					 : arg0 == 5 ? ((*P(SiftAggCol, arg3) =
										 sift_agg_member_col(P(const SiftAggSpec, arg1), (int)arg2)),
									0)
					 : arg0 == 6 ? ((*P(SiftAggCol, arg5) =
										 sift_agg_vatt_col((int)arg1, (int)arg2, (Oid)arg3, (int)arg4)),
									0)
					 : arg0 == 7
						 ? U(sift_agg_plan_json_vars(P(AggPlan, arg1), P(const Expr, arg2), true))
						 : p4(out, (uint64)P(const SiftColSchema, arg1)->ncols,
							  (uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].attno,
							  (uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].kind |
								  ((uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].type << 8) |
								  ((uint64)(P(const SiftColSchema, arg1)->cols[(int)arg2].parent >= 0) << 16) |
								  ((uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].parent << 24),
							  U(P(const SiftColSchema, arg1)->cols[(int)arg2].path)));
				goto done;
			}
		}
	done:
		(void)0;
	); }
SiftStatus sift_table_pg_is_sift_table(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_is_sift_table(in_oid)); }
SiftStatus sift_table_pg_table_am(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_relam(in_oid)); }
SiftStatus sift_table_pg_require_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_rel_must_exist(in_oid)); }
SiftStatus sift_table_pg_meta_status(Relation in_relation, int *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_meta_peek_format(in_relation).status); }
SiftStatus sift_table_pg_has_extension(bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_db_has_extension()); }
SiftStatus sift_table_pg_read_trigger(FunctionCallInfo in_fc, bool in_bool, Oid *out_old_id, Oid *out_new_id, bool *out_updated, HeapTuple *out_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TriggerData *td = (TriggerData *)(in_fc)->context;
		TupleDesc d;
		bool nl, is_upd;
		Oid old_id, new_id = InvalidOid;
		sift_check_catalog_trigger(in_fc,
		                           in_bool == 0 ? "sift.table_paths_trg" : "sift.table_option_values_trg",
		                           in_bool == 0 ? "sift.table_paths" : "sift.table_option_values");
		d = td->tg_relation->rd_att;
		is_upd = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		old_id = DatumGetObjectId(heap_getattr(td->tg_trigtuple, 1, d, &nl));
		if (nl)
			old_id = InvalidOid;
		if (is_upd) {
			new_id = DatumGetObjectId(heap_getattr(td->tg_newtuple, 1, d, &nl));
			if (nl)
				new_id = InvalidOid;
		}
		*out_new_id = new_id;
		*out_updated = is_upd;
		*out_tuple = is_upd ? td->tg_newtuple : td->tg_trigtuple;
		*out_old_id = old_id;
	); }
SiftStatus sift_table_pg_removable(GlobalVisState *globalvisstate, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TransactionId xm = in_xid;
		*out_value = !TransactionIdIsInProgress(xm) &&
		             (!TransactionIdIsNormal(xm) || TransactionIdDidCommit(xm)) &&
		             sift_vis_removable_xid(globalvisstate, xm);
	); }
void sift_table_pg_index_delete_info(Relation in_relation, TM_IndexDeleteOp *tm_indexdeleteop, GlobalVisState **out_visibility, int *out_count) {
	*out_visibility = GlobalVisTestFor(in_relation);
	*out_count = (tm_indexdeleteop)->ndeltids;
}
SiftStatus sift_table_pg_constraint_attr(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttrNumber att = InvalidAttrNumber;
#ifdef CONSTRAINT_NOTNULL
		Oid co = get_relation_constraint_oid(in_oid, in_str, true);
		HeapTuple tp = OidIsValid(co) ? SearchSysCache1(CONSTROID, ObjectIdGetDatum(co)) : NULL;
		if (HeapTupleIsValid(tp)) {
			if (((Form_pg_constraint)GETSTRUCT(tp))->contype == CONSTRAINT_NOTNULL) {
				bool nl;
				Datum v = SysCacheGetAttr(CONSTROID, tp, Anum_pg_constraint_conkey, &nl);
				if (!nl && ARR_NDIM(DatumGetArrayTypeP(v)) == 1 && ARR_DIMS(DatumGetArrayTypeP(v))[0] == 1)
					att = ((int16 *)ARR_DATA_PTR(DatumGetArrayTypeP(v)))[0];
			}
			ReleaseSysCache(tp);
		}
#endif
		*out_value = att;
	); }
SiftStatus sift_table_pg_namespace_oid(const char *in_str, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_namespace_oid(in_str, true)); }
SiftStatus sift_table_pg_relation_exists(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(in_oid))); }
SiftStatus sift_table_pg_col_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->col_am); }
SiftStatus sift_table_pg_scope_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->scope_am); }
SiftStatus sift_table_pg_inheritors(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = find_all_inheritors(in_oid, in_mode, NULL)); }
SiftStatus sift_table_pg_open_verifiable(Oid in_oid, Relation *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_tbl_open_verifiable(in_oid)); }
SiftStatus sift_table_pg_pack_context(MemoryContext *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_mem_allocset_create(CurrentMemoryContext, "sift row pack parts")); }
SiftStatus sift_table_pg_reindex_ready(Oid in_oid, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(in_oid));
		bool ok = HeapTupleIsValid(t) && ((Form_pg_index)GETSTRUCT(t))->indisvalid &&
		          ((Form_pg_index)GETSTRUCT(t))->indisready &&
		          TransactionIdEquals(HeapTupleHeaderGetXmin(t->t_data), in_xid);
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		*out_value = ok;
	); }

static FunctionCallInfo
ap_gen_init_fn(Oid fn, Expr *e, FmgrInfo *fi, int nargs, Oid coll, AggState *as)
{
	FunctionCallInfo fc = palloc0(SizeForFunctionCallInfo(nargs));
	fmgr_info(fn, fi);
	if (e)
		fmgr_info_set_expr((Node *) e, fi);
	InitFunctionCallInfoData(*fc, fi, nargs, coll, (Node *) as, NULL);
	return fc;
}
static Datum
ap_gen_invoke(AggGen *gen, AggGenAgg *ga, FunctionCallInfo fc, bool is_final, bool switch_tmp, bool *isnull)
{
	MemoryContext old = switch_tmp ? MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory) : CurrentMemoryContext;
	Datum		res;
	gen->as->curpertrans = is_final ? NULL : &ga->pertrans;
	gen->as->curperagg = is_final ? &ga->peragg : NULL;
	gen->as->curaggcontext = ga->cx;
	fc->isnull = false;
	res = FunctionCallInvoke(fc);
	*isnull = fc->isnull;
	if (switch_tmp)
		MemoryContextSwitchTo(old);
	return res;
}
static void
ap_e_s1_gen(ApStarBuild *a)
{
	uint64		sub = a->action;
	AggGen	   *gen = (AggGen *) a->aggregate;
	AggGenAgg  *ga = (AggGenAgg *) a->context;
	if (sub == 0)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->final_fn));
		HeapTuple	proc = SearchSysCache1(PROCOID, ObjectIdGetDatum((Oid) a->final_fn));
		Form_pg_aggregate ag;
		bool		inull = true;
		Datum		txt;
		SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", (Oid) a->final_fn);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &inull);
		if (!inull)
			txt = PointerGetDatum(DatumGetTextPCopy(txt));
		*a = (ApStarBuild) {
			.action = ag->aggtransfn,
			.final_fn = ag->aggfinalfn,
			.combine_fn = ag->aggcombinefn,
			.serialize_fn = ag->aggserialfn,
			.deserialize_fn = ag->aggdeserialfn,
			.transition_type = ag->aggtranstype,
			.final_extra = ag->aggfinalextra,
			.owner = ((Form_pg_proc) GETSTRUCT(proc))->proowner,
			.kind = (int64) txt,
			.index = inull,
			.object_aggregate = OBJECT_AGGREGATE,
			.object_function = OBJECT_FUNCTION
		};
		ReleaseSysCache(proc);
		ReleaseSysCache(tup);
	}
	else if (sub == 7)
		a->aggregate = ap_gen_init_fn((Oid) a->final_fn, (Expr *) a->aggregate, (FmgrInfo *) a->context, (int) a->kind, (Oid) a->combine_fn, (AggState *) a->input);
	else if (sub == 8)
	{
		bool		nl = false;
		a->action = (uint64) ap_gen_invoke(gen, ga, (FunctionCallInfo) a->input, a->final_fn != 0, a->combine_fn != 0, &nl);
		a->final_fn = nl;
	}
	else if (sub == 9)
	{
		bool		rw = DatumIsReadWriteExpandedObject((Datum) a->final_fn, false, (int16) a->kind);
		a->action = rw && MemoryContextGetParent(DatumGetEOHP((Datum) a->final_fn)->eoh_context) == (MemoryContext) a->aggregate;
		a->final_fn = rw;
	}
	else if (sub == 2)
	{
		AggAcc	   *acc = (AggAcc *) a->input;
		bool		an = (acc->n & AGGGEN_NULL) != 0;
		ga->ffc->args[0].value = MakeExpandedObjectReadOnly((Datum) acc->v0, an, ga->tlen);
		ga->ffc->args[0].isnull = an;
		*a = (ApStarBuild) {.action = (uint64) ga->nfinal | ((uint64) ga->ndirect << 16) | ((uint64) ga->finalfn.fn_strict << 32), .final_fn = an, .combine_fn = 1};
	}
	else if (sub == 5)
	{
		SiftAggGroup *g = (SiftAggGroup *) a->aggregate;
		if (a->kind == 0)
			*a = (ApStarBuild) {
				.aggregate = &g->set[a->final_fn].plain[a->combine_fn],
				.action = (uint64) g->set[a->final_fn].nk | ((uint64) g->set[a->final_fn].plain_row << 32),
				.final_fn = g->set[a->final_fn].ht.capacity,
				.combine_fn = g->off[a->combine_fn]
			};
		else
		{
			uint32		nx = sift_ht_next_occupied(&g->set[a->final_fn].ht, (uint32) a->combine_fn);
			*a = nx < g->set[a->final_fn].ht.capacity ? (ApStarBuild) {.aggregate = sift_ht_ext(&g->set[a->final_fn].ht, &g->set[a->final_fn].ht.slots[nx]) + a->serialize_fn, .action = 1, .final_fn = nx} : (ApStarBuild) {0};
		}
	}
}
SiftStatus sift_ap_star_build(ApStarBuild *a, SiftErrBuf *err) { SIFT_LEAF_TRY(ap_e_s1_gen(a)); }
