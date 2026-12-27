/*
 * host_pg/agg_plan_pg_paths.c - Unified PG Planner, Path, Plan, PathTarget,
 * PathKey, Deparse, and Explain leaf primitives, plus PG hooks, CustomPath /
 * CustomScan method tables, SQL entrypoints, and `sift_ap_try_fn`.
 */
/* check-memory: allow-allocs planner paths and plans live in the PG planner context */
#include "postgres.h"

#include "optimizer/joininfo.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/placeholder.h"
#include "optimizer/planmain.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_clause.h"
#include "utils/ruleutils.h"

#include "agg/cscan.h"
#include "agg/fuse/keys.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/found.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/date_shift.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/join.h"
#include "agg/refuse/int.h"
#include "agg/qual/pg.h"
#include "agg/star/keys.h"
#include "host_pg/agg_plan_pg.h"
#include "host_pg/plan_bridge.h"

#ifdef SIFT_TESTING
#include "tcop/tcopprot.h"
#endif

typedef SiftStatus (*ApScopePgCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*ApScopeExtCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err);

extern SiftStatus sift_rs_pl_cte_call(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_rest_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_rest_order_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte, SiftErrBuf *err);
extern bool sift_rs_pl_rest_ds_has_var(const AggPlan *p, const Expr *e);
extern void sift_rs_pl_rest_ds_add_var(AggPlan *p, Expr *e);
extern SiftStatus sift_ap_try_fn(uint32 sig, void *fn, const uint64 *a, int na, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_ops_run(uint32 entry, void *ctx, ApScopePgCb pg_cb, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out_vals, int out_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_plan_path(void *root, void *rel, void *best, void *tlist, void *clauses, void *custom_plans, void **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_scan_cb(uint32 op, void *node, void *a, void *b, int c, void **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_union_probe_cb(uint32 op, void *a, void *b, void *c, void *d, void *e, void *f, int g, void **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_scope_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
extern uint64 sift_scope_run(uint32 entry, void *ctx, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4);
extern const CustomPathMethods sift_agg_scope_path_methods;
extern const CustomPathMethods sift_agg_scope_union_path_methods;
extern SiftStatus sift_rs_join_cscan_plan(uint32 kind, PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cscan_exec(uint32 kind, uint32 op, void *node, void *a, void *b, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cb_dispatch(uint32 kind, void *ctx, uint64 a, uint64 b, uint64 *out, SiftErrBuf *err);
extern const CustomPathMethods sift_agg_join_path_methods;
extern const CustomPathMethods sift_agg_asof_path_methods;
extern const CustomPathMethods sift_agg_batch_agg_path_methods;
extern const CustomPathMethods sift_agg_push_path_methods;
extern const CustomScanMethods sift_agg_join_plan_methods;
extern const CustomScanMethods sift_agg_asof_plan_methods;
extern const CustomScanMethods sift_agg_batch_agg_plan_methods;
extern const CustomScanMethods sift_agg_push_plan_methods;

#define AP_V0(expr) ((expr), (uint64) 0)

/* ---- 1. PG Hooks, CustomPath/CustomScan Method Tables & SQL Entrypoints ---- */

static Plan *
sift_agg_plan_path_c(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_pl_rest_plan_path(root, rel, best, tlist, clauses, custom_plans, &res, &_sift_eb));
	return res;
}

const CustomPathMethods sift_agg_group_path_methods = {"Sift Aggregate", sift_agg_plan_path_c, NULL};
static set_rel_pathlist_hook_type prev_order_pathlist_hook;

static void
order_pathlist_c(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_order_pathlist_hook)
		prev_order_pathlist_hook(root, rel, rti, rte);
	SIFT_RS_CALL(NULL, sift_rs_pl_rest_order_pathlist(root, rel, rti, rte, &_sift_eb));
}

void
sift_agg_order_init(void)
{
	prev_order_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = order_pathlist_c;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_cte_cpu_ms);
Datum
sift_test_cte_cpu_ms(PG_FUNCTION_ARGS)
{
	PG_RETURN_FLOAT8(clock() * (1000.0 / CLOCKS_PER_SEC));
}

PG_FUNCTION_INFO_V1(sift_test_cte_full_join_order);
Datum
sift_test_cte_full_join_order(PG_FUNCTION_ARGS)
{
	const char *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	RawStmt    *raw = linitial_node(RawStmt, pg_parse_query(sql));
	Query	   *q = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, sql, NULL, 0, NULL));
	CommonTableExpr *base = linitial_node(CommonTableExpr, q->cteList);
	bool		needs = false;

	PG_RETURN_BOOL(sift_cte_readers_raise_alike(q, q, base, sift_cte_folded_cache(),
												SIFT_CTE_READERS_TAKE_OR_EVALUATE, 0, NULL, NIL,
												false, NULL, &needs, NULL, NULL, NULL) && needs);
}
#endif

/* ---- 2. PG Planner / Path / Plan / Deparse / Explain Leaf Ops ---- */

static Path *
ap_unique_path(PlannerInfo *root, RelOptInfo *rel, Path *path, SpecialJoinInfo *info)
{
#if PG_VERSION_NUM < 190000
 return (Path *) create_unique_path(root,rel,path,info);
#else
 return path;
#endif
}
AP_PG_CALL(sift_ap_add_path, (void *rel, void *path, SiftErrBuf *err),
	add_path((RelOptInfo *) rel, (Path *) path))
AP_PG_CALL(sift_ap_add_partial_path, (void *rel, void *path, SiftErrBuf *err),
	add_partial_path((RelOptInfo *) rel, (Path *) path))
AP_PG_CALL(sift_ap_cheapest, (void *rel, SiftErrBuf *err),
	set_cheapest((RelOptInfo *) rel))
AP_PG_CALL(sift_ap_sort_path, (void *root, void *rel, void *path, void *keys, double limit, void **out, SiftErrBuf *err),
	*out=(void *) create_sort_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, (List *) keys, limit))
AP_PG_CALL(sift_ap_incremental_sort, (void *root, void *rel, void *path, void *keys, int64 presorted, double limit, void **out, SiftErrBuf *err),
	*out=(void *) create_incremental_sort_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, (List *) keys, (int) presorted, limit))
AP_PG_CALL(sift_ap_project_path, (void *root, void *rel, void *path, void *target, void **out, SiftErrBuf *err),
	*out=(void *) create_projection_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, (PathTarget *) target))
AP_PG_CALL(sift_ap_subquery_path, (void *root, void *rel, void *path, uint64 trivial, void *keys, void *outer, void **out, SiftErrBuf *err),
	*out=(void *) create_subqueryscan_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, trivial != 0, (List *) keys, (Relids) outer))
AP_PG_CALL(sift_ap_aggregate_path, (void *root, void *rel, void *path, void *target, uint64 strategy, void *group, void *qual, double groups, void **out, SiftErrBuf *err),
	AggClauseCosts cc={0}; get_agg_clause_costs(root,AGGSPLIT_SIMPLE,&cc); *out=(void *) create_agg_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, (PathTarget *) target, (AggStrategy) strategy, AGGSPLIT_SIMPLE, (List *) group, (List *) qual, &cc, groups))
AP_PG_CALL(sift_ap_grouping_path, (void *root, void *rel, void *path, void *having, uint64 strategy, void *rollups, void **out, SiftErrBuf *err),
	AggClauseCosts cc={0}; get_agg_clause_costs(root,AGGSPLIT_SIMPLE,&cc); *out=(void *) create_groupingsets_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path, (List *) having, (AggStrategy) strategy, (List *) rollups, &cc))
AP_PG_CALL(sift_ap_empty_target, (void **out, SiftErrBuf *err),
	*out=(void *) create_empty_pathtarget())
AP_PG_CALL(sift_ap_copy_target, (void *target, void **out, SiftErrBuf *err),
	*out=(void *) copy_pathtarget((PathTarget *) target))
AP_PG_CALL(sift_ap_add_column, (void *target, void *expr, uint64 refno, SiftErrBuf *err),
	add_column_to_pathtarget((PathTarget *) target, (Expr *) expr, (Index) refno))
AP_PG_CALL(sift_ap_cost_target, (void *root, void *target, SiftErrBuf *err),
	set_pathtarget_cost_width((PlannerInfo *) root, (PathTarget *) target))
AP_PG_CALL(sift_ap_adjust_disabled, (void *path, void *lhs, void *rhs, SiftErrBuf *err),
	sift_path_adjust_disabled((Path *) path, (const Path *) lhs, (const Path *) rhs))
AP_PG_CALL(sift_ap_sort_operator, (void *key, uint64 ty, uint64 *out, SiftErrBuf *err),
	*out=(uint64) sift_pathkey_sortop((const PathKey *) key, (Oid) ty))
AP_PG_CALL(sift_ap_nulls_equal, (void *index, uint64 *out, SiftErrBuf *err),
	*out=(uint64) sift_index_nulls_not_distinct((const IndexOptInfo *) index))
AP_PG_CALL(sift_ap_outer_nulling, (void *root, void *var, void **out, SiftErrBuf *err),
	*out=(void *) sift_phv_outer_nulling((PlannerInfo *) root, (const PlaceHolderVar *) var))
AP_PG_CALL(sift_ap_copy_custom, (void *path, void **out, SiftErrBuf *err),
	*out=(void *) sift_agg_copy_custom_path((CustomPath *) path))
AP_PG_CALL(sift_ap_hashjoin_path, (void *root, void *rel, uint64 kind, void *outer, void *inner, void *extra, void *clauses, int64 parallel, uint64 aware, void *restricts, void *required, void **out, SiftErrBuf *err),
	JoinCostWorkspace ws;

				initial_cost_hashjoin((PlannerInfo *) root, &ws, (JoinType) kind, (List *) clauses, (Path *) outer, (Path *) inner, (JoinPathExtraData *) extra, (int) parallel);
				*out = create_hashjoin_path((PlannerInfo *) root, (RelOptInfo *) rel, (JoinType) kind, &ws, (JoinPathExtraData *) extra, (Path *) outer, (Path *) inner, aware != 0, (List *) restricts, (Relids) required, (List *) clauses))
AP_PG_CALL(sift_ap_target_from_list, (void *targets, void **out, SiftErrBuf *err),
	*out=(void *) make_pathtarget_from_tlist((List *) targets))
AP_PG_CALL(sift_ap_custom_path, (void *rel, void *paths, void *private_data, void *keys, void *methods, double rows, double startup, double total, void **out, SiftErrBuf *err),
	*out=(void *) sift_agg_make_path((RelOptInfo *) rel, methods != NULL ? (const CustomPathMethods *) methods : &sift_agg_scope_path_methods, rows,startup,total,(List *) paths,(List *) private_data,(List *) keys))
AP_PG_CALL(sift_ap_postgres_path, (void *root, void *rel, void *input, void *target, void *keys, double rows, void **out, SiftErrBuf *err),
	*out=(void *) sift_agg_postgres_path((PlannerInfo *) root, (RelOptInfo *) rel, (RelOptInfo *) input, (PathTarget *) target, (List *) keys, rows))
AP_PG_CALL(sift_ap_copy_path, (void *path, void **out, SiftErrBuf *err),
	Size size=IsA(path, CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath); *out=memcpy(palloc(size),path,size))
AP_PG_CALL(sift_ap_sort_tle, (void *clause, void *targets, void **out, SiftErrBuf *err),
	*out=(void *) get_sortgroupclause_tle((SortGroupClause *) clause, (List *) targets))
AP_PG_CALL(sift_ap_restrict_info, (void *root, void *expr, void **out, SiftErrBuf *err),
	*out=(void *) make_simple_restrictinfo((PlannerInfo *) root, (Expr *) expr))
AP_PG_CALL(sift_ap_join_clause, (void *root, void *lhs, void *rhs, uint64 *out, SiftErrBuf *err),
	*out=(uint64) have_relevant_joinclause((PlannerInfo *) root, (RelOptInfo *) lhs, (RelOptInfo *) rhs))
AP_PG_CALL(sift_ap_index_operand, (void *index, void *expr, int64 column, uint64 *out, SiftErrBuf *err),
	*out=(uint64) match_index_to_operand((Node *) expr, (int) column, (IndexOptInfo *) index))
AP_PG_CALL(sift_ap_parallel_inner, (void *paths, void **out, SiftErrBuf *err),
	*out=(void *) get_cheapest_parallel_safe_total_inner((List *) paths))
AP_PG_CALL(sift_ap_compare_total, (void *lhs, void *rhs, int64 *out, SiftErrBuf *err),
	*out=compare_path_costs(lhs,rhs,TOTAL_COST))
AP_PG_CALL(sift_ap_compare_startup, (void *lhs, void *rhs, uint64 fractional, double fraction, int64 *out, SiftErrBuf *err),
	*out=fractional ? compare_fractional_path_costs(lhs,rhs,fraction) : compare_path_costs(lhs,rhs,STARTUP_COST))
AP_PG_CALL(sift_ap_sort_cost, (void *root, double input, double rows, int64 width, double comparison, int64 memory, double limit, ApSortCost *out, SiftErrBuf *err),
	Path tmp={0}; sift_cost_internal_sort(&tmp,root,input,rows,width,comparison,memory,limit); *out=(ApSortCost){tmp.startup_cost,tmp.total_cost})
AP_PG_CALL(sift_ap_disabled_sort_cost, (double *out, SiftErrBuf *err),
	*out=sift_sort_disabled_cost())
AP_PG_CALL(sift_ap_unique_path, (void *root, void *rel, void *path, void *info, void **out, SiftErrBuf *err),
	*out=ap_unique_path(root,rel,path,info))
AP_PG_CALL(sift_ap_boolean_node, (uint64 value, void **out, SiftErrBuf *err),
	*out=makeBoolean(value))

AP_PG_CALL(sift_ap_base_rel, (void *root, int64 relid, void **out, SiftErrBuf *err),
	*out=(void *) find_base_rel((PlannerInfo *) root, (int) relid))
AP_PG_CALL(sift_ap_join_rel, (void *root, void *relids, void **out, SiftErrBuf *err),
	*out=(void *) find_join_rel((PlannerInfo *) root, (Relids) relids))
AP_PG_CALL(sift_ap_upper_rel, (void *root, uint64 kind, void *relids, void **out, SiftErrBuf *err),
	*out=(void *) fetch_upper_rel((PlannerInfo *) root, (UpperRelationKind) kind, (Relids) relids))
AP_PG_CALL(sift_ap_planner_rte, (void *root, uint64 index, void **out, SiftErrBuf *err),
	*out=(void *) planner_rt_fetch((Index) index, (PlannerInfo *) root))
AP_PG_CALL(sift_ap_placeholder_eval, (void *root, void *var, void **out, SiftErrBuf *err),
	*out=(void *) find_placeholder_info((PlannerInfo *) root, (PlaceHolderVar *) var)->ph_eval_at)
AP_PG_CALL(sift_ap_pathkeys_contained, (void *keys, void *other, uint64 *out, SiftErrBuf *err),
	*out=(uint64) pathkeys_contained_in((List *) keys, (List *) other))
AP_PG_CALL(sift_ap_sort_pathkeys, (void *root, void *clauses, void *targets, void **out, SiftErrBuf *err),
	*out=(void *) make_pathkeys_for_sortclauses((PlannerInfo *) root, (List *) clauses, (List *) targets))
AP_PG_CALL(sift_ap_group_hashable, (void *group, uint64 *out, SiftErrBuf *err),
	*out=(uint64) grouping_is_hashable((List *) group))
AP_PG_CALL(sift_ap_hash_limit, (uint64 *out, SiftErrBuf *err),
	*out=(uint64) get_hash_memory_limit())
AP_PG_CALL(sift_ap_parallel_safe, (void *root, void *node, uint64 *out, SiftErrBuf *err),
	*out=(uint64) is_parallel_safe((PlannerInfo *) root, (Node *) node))
AP_PG_CALL(sift_ap_sort_expression, (void *clause, void *targets, void **out, SiftErrBuf *err),
	*out=(void *) get_sortgroupclause_expr((SortGroupClause *) clause, (List *) targets))
AP_PG_CALL(sift_ap_sort_expressions, (void *clauses, void *targets, void **out, SiftErrBuf *err),
	*out=(void *) get_sortgrouplist_exprs((List *) clauses, (List *) targets))
AP_PG_CALL(sift_ap_assign_group_ref, (void *entry, void *targets, uint64 *out, SiftErrBuf *err),
	*out=(uint64) assignSortGroupRef((TargetEntry *) entry, (List *) targets))
AP_PG_CALL(sift_ap_target_member, (void *expr, void *targets, void **out, SiftErrBuf *err),
	*out=(void *) tlist_member((Expr *) expr, (List *) targets))
AP_PG_CALL(sift_ap_nonjunk_count, (void *targets, uint64 *out, SiftErrBuf *err),
	*out=(uint64) count_nonjunk_tlist_entries((List *) targets))
AP_PG_CALL(sift_ap_group_sets, (void *sets, uint64 distinct, int64 limit, void **out, SiftErrBuf *err),
	*out=(void *) expand_grouping_sets((List *) sets, distinct != 0, (int) limit))
AP_PG_CALL(sift_ap_group_clause, (uint64 refno, void *clauses, void **out, SiftErrBuf *err),
	*out=(void *) get_sortgroupref_clause_noerr((Index) refno, (List *) clauses))
AP_PG_CALL(sift_ap_deparse, (void *expr, uint64 oid, uint64 prefix, uint64 implicit, void **out, SiftErrBuf *err),
	*out=(void *) deparse_expression((Node *) expr, deparse_context_for(get_rel_name((Oid) oid), (Oid) oid), prefix != 0, implicit != 0))
AP_PG_CALL(sift_ap_pathkeys_prefix, (void *keys, void *other, ApPathPrefix *out, SiftErrBuf *err),
	int n=0; out->contained=pathkeys_count_contained_in(keys,other,&n); out->prefix=n)
AP_PG_CALL(sift_ap_equivalent_members, (void *group, int64 relid, void **out, SiftErrBuf *err),
	EquivalenceMemberIterator it;
		EquivalenceMember *em;
		List	   *ms = NIL;

		setup_eclass_member_iterator(&it, (EquivalenceClass *) group, bms_make_singleton((int) relid));
		while ((em = eclass_member_iterator_next(&it)) != NULL)
			ms = lappend(ms, em);
		*out = ms)
AP_PG_CALL(sift_ap_explain_text, (void *state, void *key, void *value, SiftErrBuf *err),
	ExplainPropertyText(key,value,state))
AP_PG_CALL(sift_ap_explain_integer, (void *state, void *key, int64 value, SiftErrBuf *err),
	ExplainPropertyInteger(key,NULL,value,state))
AP_PG_CALL(sift_ap_explain_list, (void *state, void *key, void *value, SiftErrBuf *err),
	ExplainPropertyList(key,value,state))




static SiftAggInput ap_input(const AggPlan *plan) {
const AggPlan *p = plan;
				SiftAggInput bi = {.indexoid = p->relid, .is_table = p->is_table, .nkeys = p->is_table ? p->sch.natts : 0, .part_att = p->tab_att};

				if (!p->is_table && p->index != NULL)
					sift_agg_input_init_info(&bi, p->index);
 return bi;
}
AP_PG_CALL(sift_ap_invoke_bool_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, bool v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, bool)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr, (void * fn_ptr, void * v0, void * v1, bool v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, bool, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32, (void * fn_ptr, uint32 v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool, (void * fn_ptr, uint32 v0, bool v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_u32_int, (void * fn_ptr, uint32 v0, int v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32, (void * fn_ptr, void * v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_f64, (void * fn_ptr, void * v0, double v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, double)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_f64, (void * fn_ptr, void * v0, void * v1, double v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, double)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool, (void * fn_ptr, void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_bool, (void * fn_ptr, uint32 v0, uint32 v1, bool v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32, bool)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_ptr_ptr_ptr, (void * fn_ptr, uint32 v0, uint32 v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_ptr_int, (void * fn_ptr, uint32 v0, bool v1, void * v2, int v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, bool, void *, int)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_u32_int_ptr_bool, (void * fn_ptr, uint32 v0, int v1, void * v2, bool v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, int, void *, bool)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool, (void * fn_ptr, void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, bool)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, bool v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int, (void * fn_ptr, void * v0, int v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, int)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_ptr_u32_bool, (void * fn_ptr, uint32 v0, bool v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (uint32, bool)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_i32_bool, (void * fn_ptr, void * v0, int32 v1, bool v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, int32, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_bool_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, bool v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, uint32, bool, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_void_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u32_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint32 v3, void * v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, uint32, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64_ptr_ptr, (void * fn_ptr, void * v0, double v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, double, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32, (void * fn_ptr, void * v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_f64, (void * fn_ptr, void * v0, double v1, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, double)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64, (void * fn_ptr, void * v0, void * v1, double v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, double)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_int, (void * fn_ptr, void * v0, void * v1, int v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, int)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16, (void * fn_ptr, void * v0, void * v1, int16 v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, int16)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_bool, (void * fn_ptr, void * v0, void * v1, double v2, bool v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, double, bool)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_ptr, (void * fn_ptr, void * v0, void * v1, double v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, double, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_f64_f64_ptr, (void * fn_ptr, void * v0, double v1, double v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, double, double, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_f64, (void * fn_ptr, double v0, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (double)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_f64_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (uint32)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_f64_f64_f64_f64, (void * fn_ptr, double v0, double v1, double v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (double, double, double)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, uint32, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_u32_bool, (void * fn_ptr, void * v0, void * v1, void * v2, uint32 v3, bool v4, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *, uint32, bool)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_int_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_int_ptr_int, (void * fn_ptr, void * v0, int v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, void *)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_int_u32_u32, (void * fn_ptr, uint32 v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, uint32)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u32_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (uint32)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_u32_ptr_int, (void * fn_ptr, void * v0, int v1, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u64_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_i64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=(uint64) ((int64 (*) (void *, void *)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_ptr, (void * fn_ptr, void * v0, int v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_u32_ptr_bool_ptr, (void * fn_ptr, void * v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, bool, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_ptr_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (uint32)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_bool, (void * fn_ptr, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_ptr, (void * fn_ptr, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void)) fn_ptr)()))
AP_PG_CALL(sift_ap_invoke_void_int_ptr, (void * fn_ptr, int v0, void * v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (int, void *)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_int_u32_bool, (void * fn_ptr, uint32 v0, bool v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, int16 v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, int16, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, int16 v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, int16, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_int_ptr, (void * fn_ptr, uint32 v0, uint32 v1, int v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32, int, int, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_ptr, (void * fn_ptr, uint32 v0, uint32 v1, int v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32, int, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, uint32, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_f64, (void * fn_ptr, void * v0, uint32 v1, void * v2, double v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, void *, double)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_f64_f64, (void * fn_ptr, void * v0, uint32 v1, void * v2, double v3, double v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, void *, double, double)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_f64_f64, (void * fn_ptr, void * v0, void * v1, double v2, double v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, double, double)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64_f64_f64_f64_ptr, (void * fn_ptr, void * v0, double v1, double v2, double v3, double v4, void * v5, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, double, double, double, double, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64_f64_ptr_f64_bool, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, void * v6, void * v7, double v8, double v9, double v10, void * v11, double v12, bool v13, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, void *, void *, double, double, double, void *, double, bool)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, double v6, double v7, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, double, double)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_ptr_ptr_f64_f64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, void * v4, double v5, double v6, void * v7, void * v8, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, uint32, void *, void *, double, double, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, double v4, double v5, void * v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, double, double, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64_bool_bool, (void * fn_ptr, void * v0, void * v1, int64 v2, bool v3, bool v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, int64, bool, bool)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_datum_ptr_ptr, (void * fn_ptr, uint32 v0, uint32 v1, Datum v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, uint32, Datum, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_source_open, (uint32 v0, bool v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(sift_agg_source_open((Oid) v0, v1 != 0, AccessShareLock, NULL)))
AP_PG_CALL(sift_ap_invoke_source_close, (void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(sift_agg_source_close(v0, v1 != 0, NoLock)))
AP_PG_CALL(sift_ap_invoke_compile_snapshot, (void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(*(SiftAggCompileSnap *) v1 = sift_agg_compile_snap(v0)))
AP_PG_CALL(sift_ap_invoke_date_shift_key, (void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=sift_agg_place_date_shift_key(v0, v1, v2, sift_rs_pl_rest_ds_has_var, sift_rs_pl_rest_ds_add_var))
AP_PG_CALL(sift_ap_invoke_mutate_expression, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(expression_tree_mutator(v0, (Node *(*) (Node *, void *)) fn_ptr, v1)))
AP_PG_CALL(sift_ap_invoke_clause_stage, (void * v0, void * v1, uint64 *out, SiftErrBuf *err), SiftAggInput bi=ap_input(v0); *out=(int64) sift_agg_bq_clause_stage(&bi,v1))
AP_PG_CALL(sift_ap_invoke_plan_stage, (void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), SiftAggInput bi=ap_input(v0); *out=(int64) sift_agg_bq_plan_stage(v2,&bi,v1))
AP_PG_CALL(sift_ap_invoke_stable_vector, (void * v0, void * v1, uint64 *out, SiftErrBuf *err), SiftAggInput bi=ap_input(v0); *out=sift_agg_bq_vx_stable(&bi,v1))
AP_PG_CALL(sift_ap_invoke_plan_ok, (void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), SiftAggInput bi=ap_input(v0); *out=sift_agg_pgqual_plan_ok(v2,&bi,v1))
AP_PG_CALL(sift_ap_invoke_register_qual, (void * v0, void * v1, ApRegistration *out, SiftErrBuf *err), AggPlan    *p = v0;
				SiftClause *cl = palloc(sizeof(SiftClause));
				SiftBytes	canon;

				sift_bytes_init(&canon, CurrentMemoryContext);
				if (sift_agg_clause_make_params(CurrentMemoryContext, v1, &p->spec, cl, &canon))
				{
					out->ok = 1;
					out->id = (uint64) (int64) sift_freg_add(p->freg, canon.buf, canon.len); }else{*out=(ApRegistration){0};})
AP_PG_CALL(sift_ap_invoke_scope_layout, (void * v0, void * v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((const SiftScopeOps *) v0)->layout(v1, (int) v2, v3))
AP_PG_CALL(sift_ap_invoke_column_resolver, (uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(sift_agg_resolve_column))
AP_PG_CALL(sift_ap_invoke_new_registry, (uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(sift_freg_create(CurrentMemoryContext)))
AP_PG_CALL(sift_ap_invoke_f64_u32_u32_ptr_int_f64_f64_f64_u64, (void * fn_ptr, uint32 v0, uint32 v1, void * v2, int v3, double v4, double v5, double v6, uint64 v7, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (uint32, uint32, void *, int, double, double, double, uint64)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_u32_int_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint32 v3, int v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, uint32, int, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_ptr_int, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint32 v4, void * v5, int v6, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, uint32, void *, int)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_bool_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, int v1, bool v2, void * v3, void * v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, bool, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, int v3, void * v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, uint32, int, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr_ptr_u32_bool_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint32 v4, bool v5, void * v6, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, void *, void *, void *, uint32, bool, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_f64_f64_f64_ptr_f64_f64, (void * fn_ptr, void * v0, uint32 v1, double v2, double v3, double v4, void * v5, double v6, double v7, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, double, double, double, void *, double, double)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_f64, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, double v4, double v5, double v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, double, double, double)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_bool_ptr_u32, (void * fn_ptr, void * v0, void * v1, uint32 v2, bool v3, void * v4, uint32 v5, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, uint32, bool, void *, uint32)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_bool_ptr_u32, (void * fn_ptr, void * v0, void * v1, uint32 v2, bool v3, void * v4, uint32 v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, uint32, bool, void *, uint32)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_u64, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, uint64)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_u64_u64, (void * fn_ptr, void * v0, uint32 v1, uint64 v2, uint64 v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, uint32, uint64, uint64)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_u16_u64, (void * fn_ptr, uint32 v0, void * v1, uint16 v2, uint64 v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (uint32, void *, uint16, uint64)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr_int_f64, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, int v4, double v5, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *, void *, int, double)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, bool v4, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, bool)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, int16 v2, void * v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, int16, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_ptr_f64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, double v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, uint32, void *, double, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_i16_ptr, (void * fn_ptr, void * v0, void * v1, int16 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int16, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, void * v2, bool v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, bool)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_u64_u64_int, (void * fn_ptr, uint64 v0, int v1, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (uint64, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_int, (void * fn_ptr, void * v0, uint64 v1, int v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint64, int)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_u64_int, (void * fn_ptr, int v0, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (int)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_u64, (void * fn_ptr, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_u64_u32_u64, (void * fn_ptr, uint32 v0, uint64 v1, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (uint32, uint64)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64, (void * fn_ptr, void * v0, void * v1, int64 v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, int64)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, bool v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_bool, (void * fn_ptr, void * v0, uint32 v1, bool v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_u32_u32, (void * fn_ptr, void * v0, uint32 v1, void * v2, uint32 v3, uint32 v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, void *, uint32, uint32)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_u32, (void * fn_ptr, uint32 v0, uint32 v1, uint32 v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, uint32, uint32)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64, (void * fn_ptr, void * v0, double v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, double)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, double v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, double, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int, (void * fn_ptr, void * v0, void * v1, int v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16_ptr, (void * fn_ptr, void * v0, void * v1, int16 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, int16, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr_ptr, (void * fn_ptr, void * v0, int v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, int, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, void * v2, bool v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, bool)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, void *, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_u32_ptr, (void * fn_ptr, void * v0, uint32 v1, uint32 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, uint32, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool_ptr, (void * fn_ptr, void * v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, bool, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_ptr_ptr_ptr, (void * fn_ptr, void * v0, int v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, int, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, bool v2, void * v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, bool, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_i16_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int16 (*) (void *)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_i16_u32_bool_ptr, (void * fn_ptr, uint32 v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int16 (*) (uint32, bool, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_i64_ptr_u32_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=(uint64) ((int64 (*) (void *, uint32, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_int_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, int v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, uint32, void *, int, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_ptr_ptr_f64_f64_f64, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, void * v4, double v5, double v6, double v7, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint32, void *, void *, void *, double, double, double)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, void * v5, void * v6, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_int_int_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, int v4, int v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, int, int, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_int_ptr_u32_u64_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, int v3, void * v4, uint32 v5, uint64 v6, void * v7, void * v8, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, uint32, int, void *, uint32, uint64, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_f64_f64_ptr, (void * fn_ptr, void * v0, void * v1, double v2, double v3, double v4, void * v5, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, double, double, double, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u16, (void * fn_ptr, void * v0, void * v1, void * v2, uint16 v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, uint16)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_u64, (void * fn_ptr, void * v0, uint32 v1, uint64 v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, uint64)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u32, (void * fn_ptr, void * v0, void * v1, void * v2, uint32 v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, uint32)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_int_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, int v1, int v2, void * v3, void * v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, int, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_u32_ptr_ptr, (void * fn_ptr, void * v0, int v1, void * v2, uint32 v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, void *, uint32, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_int, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, int v4, void * v5, int v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, int, void *, int)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u64_ptr, (void * fn_ptr, void * v0, int v1, uint64 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, int, uint64, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_ptr_bool_ptr, (void * fn_ptr, void * v0, int v1, void * v2, void * v3, bool v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, void *, void *, bool, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, bool v2, void * v3, void * v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, uint32, bool, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool, (void * fn_ptr, void * v0, void * v1, void * v2, bool v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, bool)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr_u32_bool_ptr_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, uint32 v4, bool v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, void *, void *, uint32, bool, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr_bool_bool_bool_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, void * v3, bool v4, bool v5, bool v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint32, void *, void *, bool, bool, bool, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, int v2, void * v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_found_column, (void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(*(SiftAggCol *) v1 = sift_agg_found_col((const SiftAggFound *) v0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u64_ptr, (void * fn_ptr, void * v0, uint64 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint64, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool_u32_u32_u32, (void * fn_ptr, void * v0, void * v1, void * v2, bool v3, uint32 v4, uint32 v5, uint32 v6, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, bool, uint32, uint32, uint32)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6)))
AP_PG_CALL(sift_ap_invoke_void, (void * fn_ptr, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void)) fn_ptr)()))
AP_PG_CALL(sift_ap_invoke_void_u64, (void * fn_ptr, uint64 v0, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (uint64)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u64, (void * fn_ptr, void * v0, uint64 v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, uint64)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u16_u32_int_ptr, (void * fn_ptr, void * v0, uint16 v1, uint32 v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, uint16, uint32, int, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u16_u32_int, (void * fn_ptr, void * v0, uint16 v1, uint32 v2, int v3, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, uint16, uint32, int)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_ptr_u32, (void * fn_ptr, void * v0, uint64 v1, void * v2, uint32 v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, uint64, void *, uint32)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i64, (void * fn_ptr, void * v0, int64 v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, int64)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_ptr, (void * fn_ptr, void * v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, bool, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_i16_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int16 (*) (uint32)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32_ptr_i16, (void * fn_ptr, void * v0, uint32 v1, void * v2, int16 v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, uint32, void *, int16)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_bool_i64_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, bool v2, bool v3, int64 v4, void * v5, void * v6, void * v7, void * v8, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, bool, bool, int64, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8))
AP_PG_CALL(sift_ap_invoke_int_int_bool_bool, (void * fn_ptr, int v0, bool v1, bool v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (int, bool, bool)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_f64_int, (void * fn_ptr, int v0, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (int)) fn_ptr)(v0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool_bool, (void * fn_ptr, void * v0, bool v1, bool v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, bool, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_hybrid_stats_flags, (void * v0, uint64 *out, SiftErrBuf *err), *out=(uint64) ((SiftHybridRun *) v0)->stats.empty | ((uint64) ((SiftHybridRun *) v0)->stats.point << 1))
AP_PG_CALL(sift_ap_invoke_worker_count, (void * v0, uint64 *out, SiftErrBuf *err), *out=(uint64) (uint32) ((ParallelContext *) v0)->nworkers)
AP_PG_CALL(sift_ap_invoke_u32_ptr, (void * fn_ptr, void * v0, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32, (void * fn_ptr, void * v0, void * v1, uint32 v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, uint32)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_int_ptr, (void * fn_ptr, void * v0, void * v1, int v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, int, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_int, (void * fn_ptr, void * v0, void * v1, int v2, int v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, int)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_u32, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint32 v4, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, uint32)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_index_attributes, (void * v0, uint64 *out, SiftErrBuf *err), *out=(uint64) ((Relation) v0)->rd_index->indnatts)
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, uint32, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_int_ptr_u32_ptr, (void * fn_ptr, void * v0, uint32 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, uint32, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_hybrid_stats, (void * v0, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(&((SiftHybridRun *) v0)->stats))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32, (void * fn_ptr, void * v0, void * v1, uint32 v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, uint32)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_void_u32_int, (void * fn_ptr, uint32 v0, int v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (uint32, int)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_int_ptr_f64_f64_int, (void * fn_ptr, void * v0, double v1, double v2, int v3, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, double, double, int)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_i32_i32_bool_ptr_ptr, (void * fn_ptr, void * v0, int32 v1, int32 v2, bool v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int32, int32, bool, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_ptr_u32_u32, (void * fn_ptr, uint32 v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (uint32, uint32)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_int_ptr_i16, (void * fn_ptr, void * v0, int16 v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, int16)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32, (void * fn_ptr, void * v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, uint32)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_f64, (void * fn_ptr, void * v0, void * v1, void * v2, double v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *, double)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_bool_ptr, (void * fn_ptr, void * v0, void * v1, int v2, bool v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, int, bool, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (void *, void *)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_bool_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, bool v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, bool, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_int_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, uint32 v4, int v5, void * v6, void * v7, bool v8, void * v9, void * v10, void * v11, void * v12, void * v13, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, void *, uint32, int, void *, void *, bool, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_int_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, void *, int, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_bool_bool, (void * fn_ptr, void * v0, void * v1, bool v2, bool v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, bool, bool)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_i64_ptr, (void * fn_ptr, uint32 v0, void * v1, int64 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (uint32, void *, int64, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_ptr_u32_bool_int_ptr, (void * fn_ptr, uint32 v0, bool v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (uint32, bool, int, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool_int, (void * fn_ptr, void * v0, bool v1, int v2, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, bool, int)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_u64_u32_ptr_ptr_ptr_int_ptr, (void * fn_ptr, uint32 v0, void * v1, void * v2, void * v3, int v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (uint32, void *, void *, void *, int, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, uint32, void *)) fn_ptr)(v0, v1, v2, v3)))

/* ---- 4. Irreducible pl_cte C-ABI Helpers (all other 70 wrappers exported from Rust) ---- */

typedef struct ApCteAdaptiveCx
{
	SIFT_PLANNER_SAVED;
	MemoryContext cx;
	MemoryContext caller;
	bool		(*runs_agg) (const PlannedStmt *);
} ApCteAdaptiveCx;

static uint64_t
ap_pl_call0(uint16_t op, const uint64_t *a, uint32_t na)
{
	uint64_t	o[8] = {0};

	SIFT_RS_CALL(NULL, sift_rs_pl_cte_call(op, a, na, o, &_sift_eb));
	return o[0];
}

#define PL_CALL(op, ...) ap_pl_call0((op), (const uint64_t[]){__VA_ARGS__}, (uint32_t) lengthof(((const uint64_t[]){__VA_ARGS__})))

PlannedStmt *
sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt, MemoryContext cx, MemoryContext cal, const PlannedStmt *pl, const PlannedStmt *rw, bool (*ra) (const PlannedStmt *))
{
	ApCteAdaptiveCx ac = {SIFT_PLANNER_SAVE, .cx = cx, .caller = cal, .runs_agg = ra};

	return (PlannedStmt *) (uintptr_t) PL_CALL(2, SIFT_U64(&ac), SIFT_U64(parse), SIFT_U64(alt), SIFT_U64(pl), SIFT_U64(rw));
}

bool sift_cte_discover_scans(Node *n, ScanDiscovery *d) { return PL_CALL(43, SIFT_U64(n), SIFT_U64(d->memo), SIFT_U64(&d->has_cte), SIFT_U64(&d->scannable)) != 0; }
bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *c, const CteRead *r, const CteWalk *w) { return PL_CALL(55, SIFT_U64(c), SIFT_U64(w->top), w->scope_only, r->raises, r->raises_below) != 0; }
bool sift_cte_lateral_share_eligible(const CommonTableExpr *c, const Query *ow, const Query *t, const CteRead *r) { return PL_CALL(56, SIFT_U64(c), SIFT_U64(ow), SIFT_U64(t), r->raises, r->raises_below) != 0; }
bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w) { return PL_CALL(71, SIFT_U64(n), SIFT_U64(w->memo), SIFT_U64(w), SIFT_U64(&w->scannable), SIFT_U64(&w->mat_agg_producer), SIFT_U64(&w->copies), SIFT_U64(&w->raises)) != 0; }
HTAB *sift_cte_scan_memo_table(const char *nm, Size k, Size e) { return hash_create(nm, 16, &(HASHCTL) {.keysize = k, .entrysize = e, .hcxt = CurrentMemoryContext}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT); }

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_unmapped_cte_scan);
Datum
sift_test_unmapped_cte_scan(PG_FUNCTION_ARGS)
{
	CteScan    *sc = makeNode(CteScan);
	PlannedStmt *st = makeNode(PlannedStmt);

	sc->scan.scanrelid = sc->ctePlanId = 1;
	st->rtable = list_make1(makeNode(RangeTblEntry));
	st->subplans = list_make1(makeNode(Result));
	PG_RETURN_BOOL(PL_CALL(90, SIFT_U64(&sc->scan.plan), SIFT_U64(st)) != 0);
}
#endif

/* ---- 5. Scope CustomPath / CustomScan Method Tables & Entrypoints ---- */

typedef struct ApScopeScanState
{
	CustomScanState css;
	void	   *rs;
} ApScopeScanState;

uint64
sift_scope_run(uint32 entry, void *ctx, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4)
{
	uint64		local[4] = {0};
	uint64	   *dst = out4 != NULL ? out4 : local;

	SIFT_RS_CALL(NULL, sift_rs_scope_ops_run(entry, ctx, sift_scope_pg_cb, ext_cb, args, n_args, dst, 4, &_sift_eb));
	return dst[0];
}

static Plan *
ap_scope_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;

	SIFT_RS_CALL(NULL, sift_rs_scope_plan_path(r, rl, b, tl, cl, cp, &plan, &_sift_eb));
	return plan;
}

const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", ap_scope_plan_path, NULL};
static void ap_sc_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(0, n, e, NULL, f, NULL, &_sift_eb)); }
static void ap_sc_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(3, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_sc_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(4, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_sc_explain(CustomScanState *n, List *a, ExplainState *e) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(5, n, a, e, 0, NULL, &_sift_eb)); }
static bool ap_sc_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *slot pg_attribute_unused()) { return true; }

static TupleTableSlot *
ap_sc_next(ScanState *ss)
{
	void	   *slot = NULL;

	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(1, ss, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}

static TupleTableSlot *
ap_sc_join_next(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));

	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}

static TupleTableSlot *
ap_sc_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	void	   *use_join = NULL;
	TupleTableSlot *slot;

	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(2, node, node->ss.ps.state, NULL, 0, &use_join, &_sift_eb));
	slot = ExecScan(&node->ss, use_join != NULL ? ap_sc_join_next : ap_sc_next, ap_sc_recheck);
	MemoryContextSwitchTo(old);
	return slot;
}

static const CustomExecMethods ap_sc_exec_methods = {.CustomName = "Sift Scope Scan", .BeginCustomScan = ap_sc_begin, .ExecCustomScan = ap_sc_exec, .EndCustomScan = ap_sc_end, .ReScanCustomScan = ap_sc_rescan, .ExplainCustomScan = ap_sc_explain};
SIFT_CSCAN_CREATE_STATE(ap_sc_create_state, ApScopeScanState, ap_sc_exec_methods, NULL)
const CustomScanMethods sift_agg_scope_scan_methods = {"Sift Scope Scan", ap_sc_create_state};

static Plan *
ap_union_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;

	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(0, r, rl, b, tl, cl, cp, 0, &plan, &_sift_eb));
	return plan;
}

static TupleTableSlot *
ap_union_exec(CustomScanState *node)
{
	void	   *slot = NULL;

	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(2, node, NULL, NULL, NULL, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}

static void ap_union_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(1, n, e, NULL, NULL, NULL, NULL, f, NULL, &_sift_eb)); }
static void ap_union_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(3, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_union_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(4, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static const CustomExecMethods ap_union_exec_methods = {.CustomName = "Sift Scope Union Semi-Probe", .BeginCustomScan = ap_union_begin, .ExecCustomScan = ap_union_exec, .EndCustomScan = ap_union_end, .ReScanCustomScan = ap_union_rescan};
SIFT_CSCAN_CREATE_STATE(ap_union_create_state, ApScopeScanState, ap_union_exec_methods, NULL)
const CustomPathMethods sift_agg_scope_union_path_methods = {"Sift Scope Union Semi-Probe", ap_union_plan, NULL};
const CustomScanMethods sift_agg_scope_union_semi_probe_methods = {"Sift Scope Union Semi-Probe", ap_union_create_state};

/* ---- 6. Join CustomPath / CustomScan Method Tables & Callbacks ---- */

static uint64
ap_jpg_call_rs(uint32 mode, uint32 kind, uint32 op, void *a, void *b, void *c, int flags)
{
	uint64		out = 0;

	if (mode == 0)
		SIFT_RS_CALL(NULL, sift_rs_join_cscan_exec(kind, op, a, b, c, flags, &out, &_sift_eb));
	else
		SIFT_RS_CALL(NULL, sift_rs_join_cb_dispatch(kind, a, (uintptr_t) b, (uintptr_t) c, &out, &_sift_eb));
	return out;
}

static Plan *
ap_jpg_plan_path(uint32 kind, PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_join_cscan_plan(kind, r, rl, b, tl, cl, cp, &res, &_sift_eb));
	return res;
}

#define AP_JPG_CS(k, op, n, a, b, f) ap_jpg_call_rs(0, (k), (op), (n), (a), (b), (f))
#define AP_JPG_CB(k, ctx, a, b) ap_jpg_call_rs(1, (k), 0, (ctx), (void *) (uintptr_t) (a), (void *) (uintptr_t) (b), 0)

static Plan *ap_join_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(0, r, rl, b, tl, cl, cp); }
static Plan *ap_asof_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(1, r, rl, b, tl, cl, cp); }
static Plan *ap_bagg_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(2, r, rl, b, tl, cl, cp); }
static Plan *ap_push_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(3, r, rl, b, tl, cl, cp); }

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", ap_join_plan, NULL};
const CustomPathMethods sift_agg_asof_path_methods = {"Sift As-Of Join", ap_asof_plan, NULL};
const CustomPathMethods sift_agg_batch_agg_path_methods = {"Sift Batch Aggregate", ap_bagg_plan, NULL};
const CustomPathMethods sift_agg_push_path_methods = {"Sift Join Key Aggregate", ap_push_plan, NULL};
const CustomPathMethods *sift_agg_push_methods(void) { return &sift_agg_push_path_methods; }

#define AP_JPG_EXEC_FNS(pfx, k) \
	static void pfx##_begin(CustomScanState *n, EState *e, int f) { AP_JPG_CS(k, 1, n, e, NULL, f); } \
	static TupleTableSlot *pfx##_next(ScanState *s) { return (TupleTableSlot *) (uintptr_t) AP_JPG_CS(k, 2, s, NULL, NULL, 0); } \
	static void pfx##_end(CustomScanState *n) { AP_JPG_CS(k, 3, n, NULL, NULL, 0); } \
	static void pfx##_rescan(CustomScanState *n) { AP_JPG_CS(k, 4, n, NULL, NULL, 0); } \
	static void pfx##_explain(CustomScanState *n, List *a, ExplainState *e) { AP_JPG_CS(k, 5, n, a, e, 0); }

AP_JPG_EXEC_FNS(ap_join, 0)
AP_JPG_EXEC_FNS(ap_asof, 1)
AP_JPG_EXEC_FNS(ap_bagg, 2)
AP_JPG_EXEC_FNS(ap_push, 3)

static TupleTableSlot *ap_join_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_join_next, ap_sc_recheck); }
static TupleTableSlot *ap_asof_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_asof_next, ap_sc_recheck); }
static TupleTableSlot *ap_bagg_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_bagg_next, ap_sc_recheck); }
static TupleTableSlot *
ap_push_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&n->ss, ap_push_next, ap_sc_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static Size ap_join_par_est(CustomScanState *n, ParallelContext *p) { return (Size) AP_JPG_CS(0, 6, n, p, NULL, p->nworkers); }
static void ap_join_par_init(CustomScanState *n, ParallelContext *p, void *c) { AP_JPG_CS(0, 7, n, p, c, p->nworkers); }
static void ap_join_par_reinit(CustomScanState *n, ParallelContext *p, void *c) { AP_JPG_CS(0, 8, n, p, c, p->nworkers); }
static void ap_join_par_worker(CustomScanState *n, shm_toc *t, void *c) { AP_JPG_CS(0, 9, n, t, c, 0); }
static void ap_join_par_shut(CustomScanState *n) { AP_JPG_CS(0, 10, n, NULL, NULL, 0); }

static const CustomExecMethods ap_join_em = {"Sift Hash Join", ap_join_begin, ap_join_exec, ap_join_end, ap_join_rescan, NULL, NULL, ap_join_par_est, ap_join_par_init, ap_join_par_reinit, ap_join_par_worker, ap_join_par_shut, ap_join_explain};
static const CustomExecMethods ap_asof_em = {.CustomName = "Sift As-Of Join", .BeginCustomScan = ap_asof_begin, .ExecCustomScan = ap_asof_exec, .EndCustomScan = ap_asof_end, .ReScanCustomScan = ap_asof_rescan, .ExplainCustomScan = ap_asof_explain};
static const CustomExecMethods ap_bagg_em = {.CustomName = "Sift Batch Aggregate", .BeginCustomScan = ap_bagg_begin, .ExecCustomScan = ap_bagg_exec, .EndCustomScan = ap_bagg_end, .ReScanCustomScan = ap_bagg_rescan, .ExplainCustomScan = ap_bagg_explain};
static const CustomExecMethods ap_push_em = {.CustomName = "Sift Join Key Aggregate", .BeginCustomScan = ap_push_begin, .ExecCustomScan = ap_push_exec, .EndCustomScan = ap_push_end, .ReScanCustomScan = ap_push_rescan, .ExplainCustomScan = ap_push_explain};

SIFT_CSCAN_CREATE_STATE(ap_join_cs, ApScopeScanState, ap_join_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_asof_cs, ApScopeScanState, ap_asof_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_bagg_cs, ApScopeScanState, ap_bagg_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_push_cs, ApScopeScanState, ap_push_em, NULL)

const CustomScanMethods sift_agg_join_plan_methods = {"Sift Hash Join", ap_join_cs};
const CustomScanMethods sift_agg_asof_plan_methods = {"Sift As-Of Join", ap_asof_cs};
const CustomScanMethods sift_agg_batch_agg_plan_methods = {"Sift Batch Aggregate", ap_bagg_cs};
const CustomScanMethods sift_agg_push_plan_methods = {"Sift Join Key Aggregate", ap_push_cs};

static bool ap_j_fact_compile(AggPlan *p, const void *arg) { return AP_JPG_CB(1, unconstify(void *, arg), (uintptr_t) p, 0) != 0; }
static void ap_j_fact_add(AggPlan *p, const void *arg) { AP_JPG_CB(2, unconstify(void *, arg), (uintptr_t) p, 0); }
static bool ap_j_gjoin_flt(void *ctx, const SiftJoinPair *pair) { return AP_JPG_CB(3, ctx, (uintptr_t) pair, 0) != 0; }
static void ap_j_par_build(void *ctx, bool to_dsm, bool *dsm_ok) { AP_JPG_CB(4, ctx, to_dsm, (uintptr_t) dsm_ok); }
static bool ap_j_asof_next(void *ctx, SiftAsofBatch *out) { return AP_JPG_CB(5, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_asof_ret(void *ctx, uint64 tag) { AP_JPG_CB(6, ctx, tag, 0); }
static bool ap_j_push_next(void *ctx, TupleTableSlot *slot) { return AP_JPG_CB(7, ctx, (uintptr_t) slot, 0) != 0; }
static bool ap_j_batch_next(void *ctx, SiftPipeBatch *out) { return AP_JPG_CB(8, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_batch_rst(void *ctx) { AP_JPG_CB(9, ctx, 0, 0); }
static bool ap_j_bagg_next(void *ctx, SiftPipeBatch *out) { return AP_JPG_CB(10, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_bagg_rst(void *ctx) { AP_JPG_CB(11, ctx, 0, 0); }
static void ap_j_rels_rst(void *arg) { AP_JPG_CB(12, arg, 0, 0); }
static void ap_j_reg_gone(void *arg) { AP_JPG_CB(13, arg, 0, 0); }
static void ap_j_sdim_fgt(void *arg) { AP_JPG_CB(14, arg, 0, 0); }
static Node *ap_j_expr_mut(Node *n, void *ctx) { return (Node *) (uintptr_t) AP_JPG_CB(15, ctx, (uintptr_t) n, 0); }
static bool ap_j_expr_walk(Node *n, void *ctx) { return AP_JPG_CB(16, ctx, (uintptr_t) n, 0) != 0; }
static bool ap_j_ps_walk(PlanState *ps, void *ctx) { return AP_JPG_CB(17, ctx, (uintptr_t) ps, 0) != 0; }

/* ---- 7. PlanBridge Globals, SQL Entrypoints, C-Only Trampolines & Callbacks ---- */

PG_FUNCTION_INFO_V1(sift_agg_explain_why);
PG_FUNCTION_INFO_V1(sift_agg_refusal_slugs);

bool		sift_explain_refusals = false;
bool		sift_refuse_notice = false;
bool		sift_refuse_count = false;
bool		sift_planning_without_sift_agg = false;
const char *const sift_agg_scope_why_subselect =
	"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units";

static const char *const ap_limit_names[] = {
#define LIMIT_NAME(id, macro, file, value, unit, what, behaviour, setting, hooked) #id,
	SIFT_LIMITS(LIMIT_NAME)
#undef LIMIT_NAME
};

const char *sift_agg_limit_name(int lim) { return ap_limit_names[lim]; }

static void ap_pb_forget_cx_cb(void *arg) { SIFT_RS_CALL(NULL, sift_rs_ap_forget_cx(arg, &_sift_eb)); }
static void ap_pb_forget_arms_xact(XactEvent ev, void *arg pg_attribute_unused()) { if (ev == XACT_EVENT_ABORT) SIFT_RS_CALL(NULL, sift_rs_ap_forget_arms(&_sift_eb)); }
static void ap_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB) SIFT_RS_CALL(NULL, sift_rs_ap_forget_arms(&_sift_eb)); }
static void ap_pb_assign_notice(bool v, void *e pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_ap_assign_notice(v,&_sift_eb)); }
static void ap_pb_assign_count(bool v, void *e pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_ap_assign_count(v,&_sift_eb)); }
static void ap_pb_normal_rels_reset(void *arg) { SIFT_RS_CALL(NULL, sift_rs_ap_normal_reset(arg,&_sift_eb)); }
static void ap_pb_mark_cte_cb(Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w) { SIFT_RS_CALL(NULL, sift_rs_ap_mark_cte(q,c,r,w,&_sift_eb)); }
static SiftStatus ap_pb_scope_rw_ext_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err) { return sift_rs_ap_scope_rw(op,a,b,c,out,err); }
static bool ap_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b) { bool result; SIFT_RS_CALL(NULL, sift_rs_ap_may_union(a,b,&result,&_sift_eb)); return result; }
static bool ap_pb_is_agg_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && (arg == NULL ? sift_is_agg_scan_excl_join_filter((const CustomScan *) p) : sift_is_agg_family_scan((const CustomScan *) p)); }
static bool ap_pb_is_par_app(const Plan *p, const void *arg pg_attribute_unused()) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static RegProcedure
ap_pb_lazy_resolve_eq_cb(void *ctx, int ic, Oid key_typid)
{
	Relation	ix = ctx;
	RegProcedure volatile proc = InvalidOid;

	SIFT_PG_TRY_QUIET();
	{
		Oid			eq = get_opfamily_member(ix->rd_opfamily[ic], ix->rd_opcintype[ic], key_typid, BTEqualStrategyNumber);

		if (!OidIsValid(eq))
			eq = get_opfamily_member(ix->rd_opfamily[ic], key_typid, key_typid, BTEqualStrategyNumber);
		if (OidIsValid(eq))
			proc = get_opcode(eq);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		proc = InvalidOid;
	}
	SIFT_PG_END_TRY_QUIET();
	return proc;
}

void *
sift_ap_pb_cb(uint32 idx)
{
	static void *const cbs[] = {
		ap_pb_forget_cx_cb, ap_pb_forget_arms_xact, ap_pb_forget_arms_subxact, ap_pb_assign_notice,
		ap_pb_assign_count, ap_pb_normal_rels_reset, ap_pb_mark_cte_cb,
		[10] = ap_pb_scope_rw_ext_cb, ap_pb_may_union_cb,
		ap_pb_lazy_resolve_eq_cb, ap_pb_is_agg_node, ap_pb_is_par_app
	};

	return idx < lengthof(cbs) ? cbs[idx] : NULL;
}

Datum sift_agg_explain_why(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, sift_rs_ap_agg_explain_why(fcinfo,&_sift_eb)); PG_RETURN_DATUM(0); }
Datum sift_agg_refusal_slugs(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, sift_rs_ap_agg_refusal_slugs(fcinfo,&_sift_eb)); PG_RETURN_DATUM(0); }
SiftAggAggPrice
sift_agg_agg_price(PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s)
{
	SiftAggAggPrice out = {0};

	SIFT_RS_CALL(NULL, sift_rs_ap_agg_price(r,l,ix,s,&out,&_sift_eb));
	return out;
}
bool sift_agg_star_fit_raw_push(const SiftAggXDim *x, const SiftStarDim *d, int k, SiftStarPush ps, SiftStarPush *o) { bool result; SIFT_RS_CALL(NULL, sift_rs_ap_star_fit(x,d,k,&ps,o,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_query(SIFT_PLANNER_PARAMS) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_query(parse,query_string,cursorOptions,boundParams,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext ca, MemoryContext *pcx, CteWalk *w, Query *pg, bool si, bool iso) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_plain_in(parse,query_string,cursorOptions,boundParams,ca,pcx,w,pg,si,iso,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *ao, CteWalk *w, MemoryContext ca, MemoryContext cx, PlannedStmt **po, MemoryContext *pcx, MemoryContext *bcx, Query *pg) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_cte_alternative(parse,query_string,cursorOptions,boundParams,ao,w,ca,cx,po,pcx,bcx,pg,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *op, CteWalk *w, bool md, MemoryContext cx, PlannedStmt *pl, PlannedStmt **po, MemoryContext *pcx) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_dimension_alternative(parse,query_string,cursorOptions,boundParams,op,w,md,cx,pl,po,pcx,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lt, MemoryContext lcx, ScanMemo *mm, const SiftJoinOrigins *jo, MemoryContext ca, PlannedStmt *bt, MemoryContext bcx, const PlannedStmt *pl) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_lateral_share_alternative(parse,query_string,cursorOptions,boundParams,lt,lcx,mm,jo,ca,bt,bcx,pl,&result,&_sift_eb)); return result; }
PlannedStmt *cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext ca) { void *result; SIFT_RS_CALL(NULL, sift_rs_ap_plan_union_buckets_alternative(parse,query_string,cursorOptions,boundParams,ca,&result,&_sift_eb)); return result; }

AP_PG_CALL(sift_ap_join_callback, (uint64 index, void **out, SiftErrBuf *err),
	static void *const cbs[] = {
		ap_j_fact_compile, ap_j_fact_add, ap_j_gjoin_flt, ap_j_par_build, ap_j_asof_next, ap_j_asof_ret,
		ap_j_push_next, ap_j_batch_next, ap_j_batch_rst, ap_j_bagg_next, ap_j_bagg_rst, ap_j_rels_rst,
		ap_j_reg_gone, ap_j_sdim_fgt, ap_j_expr_mut, ap_j_expr_walk, ap_j_ps_walk,
		(void *) &sift_agg_join_path_methods, (void *) &sift_agg_asof_path_methods, (void *) &sift_agg_batch_agg_path_methods, (void *) &sift_agg_push_path_methods,
		(void *) &sift_agg_join_plan_methods, (void *) &sift_agg_asof_plan_methods, (void *) &sift_agg_batch_agg_plan_methods, (void *) &sift_agg_push_plan_methods,
		(void *) &sift_agg_sip_path_methods, (void *) &sift_agg_topn_path_methods, (void *) &sift_agg_two_path_methods
	};

	*out = index < lengthof(cbs) ? cbs[index] : NULL)
AP_PG_CALL(sift_ap_left_join_paths, (void *planner, void *left_rel, void *right_rel, void *info, void *ids, SiftErrBuf *err),
	PlannerInfo *root = (PlannerInfo *) planner;
	RelOptInfo *outer = (RelOptInfo *) left_rel, *inner = (RelOptInfo *) right_rel;
	SpecialJoinInfo *own = copyObject((SpecialJoinInfo *) info);
	List	   *rlist = NIL;
	RelOptInfo *rel;

	own->min_lefthand = own->syn_lefthand = bms_copy(outer->relids);
	rel = build_join_rel(root, (Relids) ids, outer, inner, own, NIL, &rlist);
	add_paths_to_joinrel(root, rel, outer, inner, JOIN_LEFT, own, rlist);
	set_cheapest(rel))
AP_PG_CALL(sift_ap_materialize_paths, (void *planner, void *join_rel, void *inner_rel, void *extra, uint64 kind, void *paths, int64 count, SiftErrBuf *err),
	PlannerInfo *root = (PlannerInfo *) planner;
	RelOptInfo *jr = (RelOptInfo *) join_rel, *ir = (RelOptInfo *) inner_rel;
	JoinPathExtraData *ex = (JoinPathExtraData *) extra;
	int			nin = (int) count;
	List	   *mat = NIL;
	ListCell   *lc;

	foreach(lc, jr->pathlist)
	{
		Path	   *p = lfirst(lc);
		bool		hit = false;

		for (int i = 0; i < nin && !hit; i++)
			hit = (uintptr_t) p == (uintptr_t) ((uint64 *)paths)[i];
		if (hit)
		{
			NestPath   *nest = memcpy(palloc(sizeof(NestPath)), p, sizeof(NestPath));
			Path	   *inner = &sift_create_material_path(ir, nest->jpath.innerjoinpath)->path;
			JoinCostWorkspace cost;

			nest->jpath.innerjoinpath = inner;
			sift_initial_cost_materialized_nestloop(root, &cost, (JoinType) (int) kind, nest->jpath.outerjoinpath, inner, ex);
			final_cost_nestloop(root, nest, &cost, ex);
			mat = lappend(mat, nest);
			jr->pathlist = foreach_delete_current(jr->pathlist, lc);
		}
	}
	foreach_ptr(Path, p, mat)
		add_path(jr, p);
	list_free(mat))
AP_PG_CALL(sift_ap_count_join, (SiftErrBuf *err),
	SIFT_PLAN_COUNT(joins))
AP_PG_CALL(sift_ap_disabled_nodes, (void *path, uint64 *out, SiftErrBuf *err),
	*out=(uint32)sift_pg_path_disabled_nodes(path))
AP_PG_CALL(sift_ap_compare_disabled, (void *lhs, void *rhs, ApDisabled *out, SiftErrBuf *err),
	out->more=sift_pg_path_more_disabled(lhs,rhs);out->less=sift_pg_path_less_disabled(lhs,rhs))
AP_PG_CALL(sift_ap_set_disabled, (void *path, int64 count, SiftErrBuf *err),
	sift_pg_path_set_disabled_nodes(path,count))
AP_PG_CALL(sift_ap_outer_first, (void *path, uint64 *out, SiftErrBuf *err),
	*out=sift_agg_join_hash_outer_first(path))
AP_PG_CALL(sift_ap_sorts_outer, (void *path, uint64 *out, SiftErrBuf *err),
	*out=sift_agg_join_merge_sorts_outer(path))
AP_PG_CALL(sift_ap_allow_materialize, (void *extra, uint64 *out, SiftErrBuf *err),
	*out=sift_nestloop_materialize_allowed((const JoinPathExtraData *) extra))
AP_PG_CALL(sift_ap_unique_subpath, (void *path, void **out, SiftErrBuf *err),
	*out=sift_is_sorted_unique_path(path)?((const SiftSortedUniquePath *)path)->subpath:NULL)
AP_PG_CALL(sift_ap_join_type, (uint64 kind, uint64 *out, SiftErrBuf *err),
	*out=sift_agg_join_type_code(kind))
AP_PG_CALL(sift_ap_node_string, (void *node, void **out, SiftErrBuf *err),
	*out=nodeToString(node))
AP_PG_CALL(sift_ap_format_type, (uint64 oid, void **out, SiftErrBuf *err),
	*out=format_type_be(oid))
AP_PG_CALL(sift_ap_pushed_down, (void *info, void *ids, uint64 *out, SiftErrBuf *err),
	*out=RINFO_IS_PUSHED_DOWN((RestrictInfo *)info,(Relids)ids))
AP_PG_CALL(sift_ap_is_aggregate, (void *path, uint64 *out, SiftErrBuf *err),
	*out=sift_is_agg_path(path))

AP_PG_CALL(sift_ap_float_node, (double value, void **out, SiftErrBuf *err), *out=makeFloat(psprintf("%.0f",value)))
