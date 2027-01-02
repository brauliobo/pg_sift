/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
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
#include "agg/ffi.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "agg/planning.h"
#include "postgres/pg_plan.h"
#include "postgres/pg_exec_group.h"
#include "agg/ext.h"
#include "postgres/callbacks/plan.h"
extern const struct {
	SiftStatus (*sift_rs_ap_forget_arms)(SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_assign_notice)(bool v, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_assign_count)(bool v, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_mark_cte)(void * q, void * c, void * r, void * w, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_agg_explain_why)(void * fcinfo, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_agg_refusal_slugs)(void * fcinfo, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_agg_price)(void * root, void * rel, const void * ix, const void * spec, void * out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_may_union)(const void * a, const void * b, bool *out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_star_fit)(const void * x, const void * d, int k, const void * ps, void * result, bool *out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_query)(void * parse, const char * query_string, int cursor_options, void * bound_params, void * *out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_plain_in)(void * parse, const char * query_string, int cursor_options, void * bound_params, void * ca, void * pcx, void * w, void * pg, bool si, bool iso, void * *out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_cte_alternative)(void *parse, const char *query_string, int cursor_options, void *bound_params, void *ao, void *w,
		void *ca, void *cx, void *po, void *pcx, void *bcx, void *pg, void **out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_dimension_alternative)(void *parse, const char *query_string, int cursor_options, void *bound_params, const void *op,
		void *w, bool md, void *cx, void *pl, void *po, void *pcx, void **out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_lateral_share_alternative)(void *parse, const char *query_string, int cursor_options, void *bound_params, void *lt,
		void *lcx, void *mm, const void *jo, void *ca, void *bt, void *bcx, const void *pl, void **out, SiftErrBuf *err);
	SiftStatus (*sift_rs_ap_plan_union_buckets_alternative)(void * parse, const char * query_string, int cursor_options, void * bound_params, void * ca, void * *out, SiftErrBuf *err);
} sift_fn_tbl_0_callbacks;
#define sift_rs_ap_forget_arms (sift_fn_tbl_0_callbacks.sift_rs_ap_forget_arms)
#define sift_rs_ap_assign_notice (sift_fn_tbl_0_callbacks.sift_rs_ap_assign_notice)
#define sift_rs_ap_assign_count (sift_fn_tbl_0_callbacks.sift_rs_ap_assign_count)
#define sift_rs_ap_mark_cte (sift_fn_tbl_0_callbacks.sift_rs_ap_mark_cte)
#define sift_rs_ap_agg_explain_why (sift_fn_tbl_0_callbacks.sift_rs_ap_agg_explain_why)
#define sift_rs_ap_agg_refusal_slugs (sift_fn_tbl_0_callbacks.sift_rs_ap_agg_refusal_slugs)
#define sift_rs_ap_agg_price (sift_fn_tbl_0_callbacks.sift_rs_ap_agg_price)
#define sift_rs_ap_may_union (sift_fn_tbl_0_callbacks.sift_rs_ap_may_union)
#define sift_rs_ap_star_fit (sift_fn_tbl_0_callbacks.sift_rs_ap_star_fit)
#define sift_rs_ap_plan_query (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_query)
#define sift_rs_ap_plan_plain_in (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_plain_in)
#define sift_rs_ap_plan_cte_alternative (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_cte_alternative)
#define sift_rs_ap_plan_dimension_alternative (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_dimension_alternative)
#define sift_rs_ap_plan_lateral_share_alternative (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_lateral_share_alternative)
#define sift_rs_ap_plan_union_buckets_alternative (sift_fn_tbl_0_callbacks.sift_rs_ap_plan_union_buckets_alternative)
#ifdef SIFT_TESTING
#include "tcop/tcopprot.h"
#endif
extern SiftStatus sift_rs_cte_adaptive_plan(void *cx, void *parse, const void *alt, const void *plain, const void *rewritten, PlannedStmt **out, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_discover_scans(void *node, void *memo, bool *has_cte, bool *scannable, bool *found, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_reads_scannable(void *node, void *memo, void *walk, bool *scannable, bool *producer, int *copies, bool *raises, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_test_unmapped(void *plan, void *stmt, bool *out, SiftErrBuf *err);
#define sift_rs_pl_rest_plan_path ((SiftStatus (*)(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out_plan, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[350])
#define sift_rs_pl_rest_order_pathlist ((SiftStatus (*)(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[349])
#define sift_rs_scope_plan_path ((SiftStatus (*)(void *root, void *rel, void *best, void *tlist, void *clauses, void *custom_plans, void **out_plan, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[359])
extern const CustomPathMethods sift_agg_scope_path_methods;
#define sift_rs_join_cscan_plan ((SiftStatus (*)(uint32 kind, PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[345])
#define sift_rs_join_cscan_exec ((SiftStatus (*)(uint32 kind, uint32 op, void *node, void *a, void *b, int flags, uint64 *out, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[344])
#define sift_rs_join_cb_dispatch ((SiftStatus (*)(uint32 kind, void *ctx, void *a, void *b, uint64 *out, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[343])
extern const CustomPathMethods sift_agg_join_path_methods;
extern const CustomPathMethods sift_agg_asof_path_methods;
extern const CustomPathMethods sift_agg_batch_agg_path_methods;
extern const CustomPathMethods sift_agg_push_path_methods;
extern const CustomScanMethods sift_agg_join_plan_methods;
extern const CustomScanMethods sift_agg_asof_plan_methods;
extern const CustomScanMethods sift_agg_batch_agg_plan_methods;
extern const CustomScanMethods sift_agg_push_plan_methods;
static Plan * sift_agg_plan_path_c(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans) {
	Plan	   *res = NULL;
	SIFT_RS_CALL(NULL, sift_rs_pl_rest_plan_path(root, rel, best, tlist, clauses, custom_plans, &res, &_sift_eb));
	return res;
}
const CustomPathMethods sift_agg_group_path_methods = {"Sift Aggregate", sift_agg_plan_path_c, NULL};
static set_rel_pathlist_hook_type prev_order_pathlist_hook;
static void order_pathlist_c(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_order_pathlist_hook)
		prev_order_pathlist_hook(root, rel, rti, rte);
	SIFT_RS_CALL(NULL, sift_rs_pl_rest_order_pathlist(root, rel, rti, rte, &_sift_eb));
}
void sift_agg_order_init(void) {
	prev_order_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = order_pathlist_c;
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_cte_cpu_ms);
Datum sift_test_cte_cpu_ms(PG_FUNCTION_ARGS) { PG_RETURN_FLOAT8(clock() * (1000.0 / CLOCKS_PER_SEC)); }
PG_FUNCTION_INFO_V1(sift_test_cte_full_join_order);
Datum sift_test_cte_full_join_order(PG_FUNCTION_ARGS) {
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
static Path * ap_unique_path(PlannerInfo *root, RelOptInfo *rel, Path *path, SpecialJoinInfo *info) {
#if PG_VERSION_NUM < 190000
 return (Path *) create_unique_path(root,rel,path,info);
#else
 return path;
#endif
}
void
sift_add_path(RelOptInfo *rel, Path *path)
{
#if PG_VERSION_NUM < 180000
	if (path != NULL && path->total_cost >= disable_cost && rel->pathlist != NIL)
	{
		double		ndis = floor(path->total_cost / disable_cost);
		double		min_dis = ndis;
		Cost		nreal = sift_strip_disable_cost(path->total_cost);
		ListCell   *lc;

		/*
		 * PG 17 encodes disabled nodes as +disable_cost (1e10), which makes
		 * add_path()'s 1.01 fuzz factor treat any two paths with the same
		 * disable count as COSTS_EQUAL (1e8 fuzz). Temporarily strip only the
		 * disable count shared by ALL paths in rel->pathlist and path itself so
		 * real costs decide dominance without ever making a disabled path beat
		 * an enabled (or less-disabled) path such as an Index/Bitmap Scan.
		 */
		foreach(lc, rel->pathlist)
		{
			Path	   *old = (Path *) lfirst(lc);
			double		odis = old->total_cost >= disable_cost ? floor(old->total_cost / disable_cost) : 0.0;

			if (odis < min_dis)
				min_dis = odis;
			if (odis == ndis &&
				old->param_info == path->param_info &&
				old->parallel_workers == path->parallel_workers &&
				sift_strip_disable_cost(old->total_cost) * 1.01 < nreal)
				return;
		}
		if (min_dis > 0.0)
		{
			Cost		shift = min_dis * disable_cost;
			Path	   *shifted[64];
			bool		shifted_startup[64];
			int			nshifted = 0;

			foreach(lc, rel->pathlist)
			{
				Path	   *old = (Path *) lfirst(lc);

				if (old->total_cost >= disable_cost && floor(old->total_cost / disable_cost) == ndis &&
					old->param_info == path->param_info &&
					old->parallel_workers == path->parallel_workers &&
					nreal * 1.01 < sift_strip_disable_cost(old->total_cost))
				{
					rel->pathlist = foreach_delete_current(rel->pathlist, lc);
					continue;
				}
				if (nshifted < 63)
				{
					bool		hs = old->startup_cost >= shift;

					old->total_cost -= shift;
					if (hs)
						old->startup_cost -= shift;
					shifted[nshifted] = old;
					shifted_startup[nshifted] = hs;
					nshifted++;
				}
			}
			{
				bool		hs = path->startup_cost >= shift;

				path->total_cost -= shift;
				if (hs)
					path->startup_cost -= shift;
				shifted[nshifted] = path;
				shifted_startup[nshifted] = hs;
				nshifted++;
			}

			add_path(rel, path);

			foreach(lc, rel->pathlist)
			{
				Path	   *p = (Path *) lfirst(lc);

				for (int i = 0; i < nshifted; i++)
				{
					if (shifted[i] == p)
					{
						p->total_cost += shift;
						if (shifted_startup[i])
							p->startup_cost += shift;
						break;
					}
				}
			}
			return;
		}
	}
#endif
	add_path(rel, path);
}

AP_PG_CALL(sift_ap_add_path, (void *rel, void *path, SiftErrBuf *err),
	sift_add_path((RelOptInfo *) rel, (Path *) path))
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
AP_PG_CALL(sift_ap_aggregate_path,
		   (void *root, void *rel, void *path, void *target, uint64 strategy, void *group, void *qual, double groups, void **out, SiftErrBuf *err),
		   AggClauseCosts cc = {0};
		   get_agg_clause_costs(root, AGGSPLIT_SIMPLE, &cc);
		   *out = (void *) create_agg_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path,
										   (PathTarget *) target, (AggStrategy) strategy, AGGSPLIT_SIMPLE,
										   (List *) group, (List *) qual, &cc, groups))
AP_PG_CALL(sift_ap_grouping_path,
		   (void *root, void *rel, void *path, void *having, uint64 strategy, void *rollups, void **out, SiftErrBuf *err),
		   AggClauseCosts cc = {0};
		   get_agg_clause_costs(root, AGGSPLIT_SIMPLE, &cc);
		   *out = (void *) create_groupingsets_path((PlannerInfo *) root, (RelOptInfo *) rel, (Path *) path,
													(List *) having, (AggStrategy) strategy, (List *) rollups, &cc))
AP_PG_CALL(sift_ap_adjust_disabled, (void *path, void *lhs, void *rhs, SiftErrBuf *err), sift_path_adjust_disabled((Path *) path, (const Path *) lhs, (const Path *) rhs))
AP_PG_CALL(sift_ap_sort_operator, (void *key, uint64 ty, uint64 *out, SiftErrBuf *err), *out=(uint64) sift_pathkey_sortop((const PathKey *) key, (Oid) ty))
AP_PG_CALL(sift_ap_outer_nulling, (void *root, void *var, void **out, SiftErrBuf *err), *out=(void *) sift_phv_outer_nulling((PlannerInfo *) root, (const PlaceHolderVar *) var))
AP_PG_CALL(sift_ap_copy_custom, (void *path, void **out, SiftErrBuf *err), *out=(void *) sift_agg_copy_custom_path((CustomPath *) path))
AP_PG_CALL(sift_ap_hashjoin_path, (void *root, void *rel, uint64 kind, void *outer, void *inner, void *extra, void *clauses, int64 parallel, uint64 aware, void *restricts, void *required, void **out, SiftErrBuf *err),
	JoinCostWorkspace ws;
				initial_cost_hashjoin((PlannerInfo *) root, &ws, (JoinType) kind, (List *) clauses, (Path *) outer, (Path *) inner, (JoinPathExtraData *) extra, (int) parallel);
				*out = create_hashjoin_path((PlannerInfo *) root, (RelOptInfo *) rel, (JoinType) kind, &ws, (JoinPathExtraData *) extra, (Path *) outer, (Path *) inner, aware != 0, (List *) restricts, (Relids) required, (List *) clauses))
AP_PG_CALL(sift_ap_postgres_path, (void *root, void *rel, void *input, void *target, void *keys, double rows, void **out, SiftErrBuf *err),
	*out=(void *) sift_agg_postgres_path((PlannerInfo *) root, (RelOptInfo *) rel, (RelOptInfo *) input, (PathTarget *) target, (List *) keys, rows))
AP_PG_CALL(sift_ap_copy_path, (void *path, void **out, SiftErrBuf *err),
	Size size=IsA(path, CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath); *out=memcpy(palloc(size),path,size))
AP_PG_CALL(sift_ap_sort_tle, (void *clause, void *targets, void **out, SiftErrBuf *err), *out=(void *) get_sortgroupclause_tle((SortGroupClause *) clause, (List *) targets))
AP_PG_CALL(sift_ap_restrict_info, (void *root, void *expr, void **out, SiftErrBuf *err), *out=(void *) make_simple_restrictinfo((PlannerInfo *) root, (Expr *) expr))
AP_PG_CALL(sift_ap_join_clause, (void *root, void *lhs, void *rhs, uint64 *out, SiftErrBuf *err), *out=(uint64) have_relevant_joinclause((PlannerInfo *) root, (RelOptInfo *) lhs, (RelOptInfo *) rhs))
AP_PG_CALL(sift_ap_index_operand, (void *index, void *expr, int64 column, uint64 *out, SiftErrBuf *err), *out=(uint64) match_index_to_operand((Node *) expr, (int) column, (IndexOptInfo *) index))
AP_PG_CALL(sift_ap_parallel_inner, (void *paths, void **out, SiftErrBuf *err), *out=(void *) get_cheapest_parallel_safe_total_inner((List *) paths))
AP_PG_CALL(sift_ap_compare_total, (void *lhs, void *rhs, int64 *out, SiftErrBuf *err), *out=compare_path_costs(lhs,rhs,TOTAL_COST))
AP_PG_CALL(sift_ap_compare_startup, (void *lhs, void *rhs, uint64 fractional, double fraction, int64 *out, SiftErrBuf *err),
	*out=fractional ? compare_fractional_path_costs(lhs,rhs,fraction) : compare_path_costs(lhs,rhs,STARTUP_COST))
AP_PG_CALL(sift_ap_sort_cost,
		   (void *root, double input, double rows, int64 width, double comparison, int64 memory, double limit, ApSortCost *out, SiftErrBuf *err),
		   Path tmp = {.type = T_Path};
		   sift_cost_internal_sort(&tmp, root, input, rows, width, comparison, memory, limit);
		   *out = (ApSortCost){tmp.startup_cost, tmp.total_cost})
AP_PG_CALL(sift_ap_disabled_sort_cost, (double *out, SiftErrBuf *err), *out=sift_sort_disabled_cost())
AP_PG_CALL(sift_ap_unique_path, (void *root, void *rel, void *path, void *info, void **out, SiftErrBuf *err), *out=ap_unique_path(root,rel,path,info))
AP_PG_CALL(sift_ap_boolean_node, (uint64 value, void **out, SiftErrBuf *err), *out=makeBoolean(value))
AP_PG_CALL(sift_ap_placeholder_eval, (void *root, void *var, void **out, SiftErrBuf *err), *out=(void *) find_placeholder_info((PlannerInfo *) root, (PlaceHolderVar *) var)->ph_eval_at)
AP_PG_CALL(sift_ap_pathkeys_contained, (void *keys, void *other, uint64 *out, SiftErrBuf *err), *out=(uint64) pathkeys_contained_in((List *) keys, (List *) other))
AP_PG_CALL(sift_ap_sort_pathkeys, (void *root, void *clauses, void *targets, void **out, SiftErrBuf *err), *out=(void *) make_pathkeys_for_sortclauses((PlannerInfo *) root, (List *) clauses, (List *) targets))
AP_PG_CALL(sift_ap_group_hashable, (void *group, uint64 *out, SiftErrBuf *err), *out=(uint64) grouping_is_hashable((List *) group))
AP_PG_CALL(sift_ap_parallel_safe, (void *root, void *node, uint64 *out, SiftErrBuf *err), *out=(uint64) is_parallel_safe((PlannerInfo *) root, (Node *) node))
AP_PG_CALL(sift_ap_sort_expressions, (void *clauses, void *targets, void **out, SiftErrBuf *err), *out=(void *) get_sortgrouplist_exprs((List *) clauses, (List *) targets))
AP_PG_CALL(sift_ap_assign_group_ref, (void *entry, void *targets, uint64 *out, SiftErrBuf *err), *out=(uint64) assignSortGroupRef((TargetEntry *) entry, (List *) targets))
AP_PG_CALL(sift_ap_target_member, (void *expr, void *targets, void **out, SiftErrBuf *err), *out=(void *) tlist_member((Expr *) expr, (List *) targets))
AP_PG_CALL(sift_ap_group_sets, (void *sets, uint64 distinct, int64 limit, void **out, SiftErrBuf *err), *out=(void *) expand_grouping_sets((List *) sets, distinct != 0, (int) limit))
AP_PG_CALL(sift_ap_group_clause, (uint64 refno, void *clauses, void **out, SiftErrBuf *err), *out=(void *) get_sortgroupref_clause_noerr((Index) refno, (List *) clauses))
AP_PG_CALL(sift_ap_deparse, (void *expr, uint64 oid, uint64 prefix, uint64 implicit, void **out, SiftErrBuf *err),
	*out=(void *) deparse_expression((Node *) expr, deparse_context_for(get_rel_name((Oid) oid), (Oid) oid), prefix != 0, implicit != 0))
AP_PG_CALL(sift_ap_pathkeys_prefix, (void *keys, void *other, ApPathPrefix *out, SiftErrBuf *err), int n = 0;
		   out->contained = pathkeys_count_contained_in(keys, other, &n); out->prefix = n)
AP_PG_CALL(sift_ap_equivalent_members, (void *group, int64 relid, void **out, SiftErrBuf *err),
	EquivalenceMemberIterator it;
		EquivalenceMember *em;
		List	   *ms = NIL;
		setup_eclass_member_iterator(&it, (EquivalenceClass *) group, bms_make_singleton((int) relid));
		while ((em = eclass_member_iterator_next(&it)) != NULL)
			ms = lappend(ms, em);
		*out = ms)
typedef struct ApCteAdaptiveCx {
	SIFT_PLANNER_SAVED;
	MemoryContext cx;
	MemoryContext caller;
	bool		(*runs_agg) (const PlannedStmt *);
} ApCteAdaptiveCx;
PlannedStmt * sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt, MemoryContext cx, MemoryContext cal, const PlannedStmt *pl, const PlannedStmt *rw, bool (*ra) (const PlannedStmt *)) {
	ApCteAdaptiveCx ac = {SIFT_PLANNER_SAVE, .cx = cx, .caller = cal, .runs_agg = ra};
	PlannedStmt *result;
	SIFT_RS_CALL(NULL, sift_rs_cte_adaptive_plan(&ac, parse, alt, pl, rw, &result, &_sift_eb));
	return result;
}
bool sift_cte_discover_scans(Node *n, ScanDiscovery *d) {
	bool found;
	SIFT_RS_CALL(NULL, sift_rs_cte_discover_scans(n, d->memo, &d->has_cte, &d->scannable, &found, &_sift_eb));
	return found;
}
bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w) {
	SIFT_RS_CALL(NULL, sift_rs_cte_reads_scannable(n, w->memo, w, &w->scannable, &w->mat_agg_producer, &w->copies, &w->raises, &_sift_eb));
	return false;
}
HTAB *sift_cte_scan_memo_table(const char *nm, Size k, Size e) { return hash_create(nm, 16, &(HASHCTL) {.keysize = k, .entrysize = e, .hcxt = CurrentMemoryContext}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_unmapped_cte_scan);
Datum sift_test_unmapped_cte_scan(PG_FUNCTION_ARGS) {
	bool result;
	CteScan    *sc = makeNode(CteScan);
	PlannedStmt *st = makeNode(PlannedStmt);
	sc->scan.scanrelid = sc->ctePlanId = 1;
	st->rtable = list_make1(makeNode(RangeTblEntry));
	st->subplans = list_make1(makeNode(Result));
	SIFT_RS_CALL(NULL, sift_rs_cte_test_unmapped(&sc->scan.plan, st, &result, &_sift_eb));
	PG_RETURN_BOOL(result);
}
#endif
typedef struct ApScopeScanState {
	CustomScanState css;
	void	   *rs;
} ApScopeScanState;
static Plan * ap_scope_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) {
	void	   *plan = NULL;
	SIFT_RS_CALL(NULL, sift_rs_scope_plan_path(r, rl, b, tl, cl, cp, &plan, &_sift_eb));
	return plan;
}
const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", ap_scope_plan_path, NULL};
static bool ap_sc_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *slot pg_attribute_unused()) { return true; }
static uint64 ap_jpg_call_rs(uint32 mode, uint32 kind, uint32 op, void *a, void *b, void *c, int flags) {
	uint64		out = 0;
	if (mode == 0)
		SIFT_RS_CALL(NULL, sift_rs_join_cscan_exec(kind, op, a, b, c, flags, &out, &_sift_eb));
	else
		SIFT_RS_CALL(NULL, sift_rs_join_cb_dispatch(kind, a, b, c, &out, &_sift_eb));
	return out;
}
static Plan * ap_jpg_plan_path(uint32 kind, PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) {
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
AP_JPG_EXEC_FNS(ap_join, 0) AP_JPG_EXEC_FNS(ap_asof, 1) AP_JPG_EXEC_FNS(ap_bagg, 2) AP_JPG_EXEC_FNS(ap_push, 3) static TupleTableSlot *ap_join_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_join_next, ap_sc_recheck); }
static TupleTableSlot *ap_asof_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_asof_next, ap_sc_recheck); }
static TupleTableSlot *ap_bagg_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_bagg_next, ap_sc_recheck); }
static TupleTableSlot * ap_push_exec(CustomScanState *n)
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
bool ap_j_expr_walk(Node *n, void *ctx) { return AP_JPG_CB(16, ctx, (uintptr_t) n, 0) != 0; }
static bool ap_j_ps_walk(PlanState *ps, void *ctx) { return AP_JPG_CB(17, ctx, (uintptr_t) ps, 0) != 0; }
AP_PG_CALL(sift_ap_walk_lookup_reads, (PlanState *ps, void *reads, bool *out, SiftErrBuf *err),
    *out = planstate_tree_walker(ps, ap_j_ps_walk, reads))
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
void ap_pb_forget_arms_xact(XactEvent ev, void *arg pg_attribute_unused()) { if (ev == XACT_EVENT_ABORT) SIFT_RS_CALL(NULL, sift_rs_ap_forget_arms(&_sift_eb)); }
void ap_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_ABORT_SUB)
		SIFT_RS_CALL(NULL, sift_rs_ap_forget_arms(&_sift_eb));
}
void ap_pb_assign_notice(bool v, void *e pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_ap_assign_notice(v,&_sift_eb)); }
void ap_pb_assign_count(bool v, void *e pg_attribute_unused()) { SIFT_RS_CALL(NULL, sift_rs_ap_assign_count(v,&_sift_eb)); }
void ap_pb_mark_cte_cb(Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w) { SIFT_RS_CALL(NULL, sift_rs_ap_mark_cte(q,c,r,w,&_sift_eb)); }
static bool ap_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b) {
	bool result;
	SIFT_RS_CALL(NULL, sift_rs_ap_may_union(a, b, &result, &_sift_eb));
	return result;
}
void sift_ap_fuse_union(SiftAggFuseArm *arm) {
    arm->may_union = ap_pb_may_union_cb;
}
Datum sift_agg_explain_why(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_ap_agg_explain_why(fcinfo, &_sift_eb));
	PG_RETURN_DATUM(0);
}
Datum sift_agg_refusal_slugs(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_ap_agg_refusal_slugs(fcinfo, &_sift_eb));
	PG_RETURN_DATUM(0);
}
SiftAggAggPrice sift_agg_agg_price(PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s) {
	SiftAggAggPrice out = {0};
	SIFT_RS_CALL(NULL, sift_rs_ap_agg_price(r,l,ix,s,&out,&_sift_eb));
	return out;
}
bool sift_agg_star_fit_raw_push(const SiftAggXDim *x, const SiftStarDim *d, int k, SiftStarPush ps, SiftStarPush *o) {
	bool result;
	SIFT_RS_CALL(NULL, sift_rs_ap_star_fit(x, d, k, &ps, o, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_query(SIFT_PLANNER_PARAMS) {
	void *result;
	SIFT_RS_CALL(NULL, sift_rs_ap_plan_query(parse, query_string, cursorOptions, boundParams, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext ca, MemoryContext *pcx, CteWalk *w, Query *pg, bool si, bool iso) {
	void *result;
	SIFT_RS_CALL(NULL, sift_rs_ap_plan_plain_in(parse, query_string, cursorOptions, boundParams, ca, pcx, w, pg, si,
												iso, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *ao, CteWalk *w, MemoryContext ca, MemoryContext cx, PlannedStmt **po, MemoryContext *pcx, MemoryContext *bcx, Query *pg) {
	void *result;
	SIFT_RS_CALL(NULL, sift_rs_ap_plan_cte_alternative(parse, query_string, cursorOptions, boundParams, ao, w, ca,
													   cx, po, pcx, bcx, pg, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *op, CteWalk *w, bool md, MemoryContext cx, PlannedStmt *pl, PlannedStmt **po, MemoryContext *pcx) {
	void *result;
	SIFT_RS_CALL(NULL, sift_rs_ap_plan_dimension_alternative(parse, query_string, cursorOptions, boundParams, op, w,
															 md, cx, pl, po, pcx, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lt, MemoryContext lcx, ScanMemo *mm, const SiftJoinOrigins *jo, MemoryContext ca, PlannedStmt *bt, MemoryContext bcx, const PlannedStmt *pl) {
	void *result;
	SIFT_RS_CALL(NULL,
				 sift_rs_ap_plan_lateral_share_alternative(parse, query_string, cursorOptions, boundParams, lt, lcx,
														   mm, jo, ca, bt, bcx, pl, &result, &_sift_eb));
	return result;
}
PlannedStmt * cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext ca) {
	void *result;
	SIFT_RS_CALL(NULL, sift_rs_ap_plan_union_buckets_alternative(parse, query_string, cursorOptions, boundParams,
																 ca, &result, &_sift_eb));
	return result;
}

SiftStatus sift_ap_join_callback(uint64 index, void **out, SiftErrBuf *err) {
	static void *const cbs[] = {
		[17] = (void *) &sift_agg_join_path_methods, (void *) &sift_agg_asof_path_methods, (void *) &sift_agg_batch_agg_path_methods, (void *) &sift_agg_push_path_methods,
		(void *) &sift_agg_join_plan_methods, (void *) &sift_agg_asof_plan_methods, (void *) &sift_agg_batch_agg_plan_methods, (void *) &sift_agg_push_plan_methods,
		(void *) &sift_agg_sip_path_methods, (void *) &sift_agg_topn_path_methods, (void *) &sift_agg_two_path_methods
	};

	(void) err;
	*out = index < lengthof(cbs) ? cbs[index] : NULL;
	return SIFT_STATUS_OK;
}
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
	foreach(lc, jr->pathlist) {
		Path	   *p = lfirst(lc);
		bool		hit = false;
		for (int i = 0; i < nin && !hit; i++)
			hit = p == (Path *) ((NestPath *const *) paths)[i];
		if (hit) {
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
AP_PG_CALL(sift_ap_count_join, (SiftErrBuf *err), SIFT_PLAN_COUNT(joins))
AP_PG_CALL(sift_ap_disabled_nodes, (void *path, uint64 *out, SiftErrBuf *err), *out=(uint32)sift_pg_path_disabled_nodes(path))
AP_PG_CALL(sift_ap_compare_disabled, (void *lhs, void *rhs, ApDisabled *out, SiftErrBuf *err),
	out->more=sift_pg_path_more_disabled(lhs,rhs);out->less=sift_pg_path_less_disabled(lhs,rhs))
SiftStatus sift_ap_set_disabled(void *path, int64 count, SiftErrBuf *err) {
	(void) err;
	sift_pg_path_set_disabled_nodes(path, count);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ap_allow_materialize(void *extra, uint64 *out, SiftErrBuf *err) {
	(void) err;
	*out = sift_nestloop_materialize_allowed((const JoinPathExtraData *) extra);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ap_unique_subpath(void *path, void **out, SiftErrBuf *err) {
	(void) err;
	*out = sift_is_sorted_unique_path(path) ? ((const SiftSortedUniquePath *) path)->subpath : NULL;
	return SIFT_STATUS_OK;
}
SiftStatus
sift_ap_join_type(uint64 kind, uint64 *out, SiftErrBuf *err)
{
	(void) err;
	*out = sift_agg_join_type_code(kind);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ap_pushed_down(void *info, void *ids, uint64 *out, SiftErrBuf *err)
{
	(void) err;
	*out = RINFO_IS_PUSHED_DOWN((RestrictInfo *) info, (Relids) ids);
	return SIFT_STATUS_OK;
}
AP_PG_CALL(sift_ap_base_plan, (void *query, void *text, int options, void *params, void **out, SiftErrBuf *err),
#if PG_VERSION_NUM >= 190000
    *out = sift_hybrid_plan_base(query, text, options, params, NULL)
#else
    *out = sift_hybrid_plan_base(query, text, options, params)
#endif
)
#include "bm25/runs.h"
#include "bm25/segment/segment.h"
#include "access/visibilitymap.h"
#include "catalog/index.h"
#include "optimizer/planner.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/sift.h"
#define AP_U2P(x) ((void *) (uintptr_t) (x))
extern void sift_ap_hyb_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte);
extern void sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex);
typedef struct ApHybShell
{
	CustomScanState css;
	void	   *rs;
	SiftRsOwned *rs_owned;
	IndexInfo  *iinfo;
	TupleTableSlot *heapslot;
	ItemPointerData out_tid;
	SiftVis		vis;
	SiftPar		par;
	SiftHybridStore store;
	SiftStoreSchema tsch;
	Buffer		vmbuf;
	SiftMatchKeys matches;
	SiftPageMatch pm;
	SiftAggScanStats fstats;
	SiftAggParOwner owner;
	SiftAggParShape shape;
	SiftAggParEngine eng;
	SiftHybridStats stats, a_stats;
} ApHybShell;
static set_rel_pathlist_hook_type ap_prev_hyb_pathlist_hook;
static create_upper_paths_hook_type ap_prev_hyb_upper_hook;
static planner_hook_type ap_prev_hyb_planner_hook;
static bool ap_semi_planning = false;
static ApHybShell *ap_cur_par_shell;
void
sift_ap_s1_call(uint32 entry, S1Io *io)
{
	SIFT_RS_CALL(NULL, sift_rs_s1_call(entry, io, &_sift_eb));
}
static inline uint64
ap_s1_call(uint32 entry, uint64 a0, uint64 a1, uint64 a2, uint64 a3, uint64 a4, uint64 a5, int64 i0, int64 i1)
{
	S1Io		io = {.subject = a0, .input = a1, .context = a2, .target = a3, .data = a4, .callback = a5, .mode = i0, .detail = i1};
	sift_ap_s1_call(entry, &io);
	return io.out[0];
}
bool sift_ap_semi_planning(void) { return ap_semi_planning; }
text *
ap_hyb_index_text(void *arg)
{
	ApHybShell *sh = (ApHybShell *) arg;
	Datum		v[INDEX_MAX_KEYS];
	bool		nu[INDEX_MAX_KEYS];
	FormIndexDatum(sh->iinfo, sh->heapslot, sh->css.ss.ps.state, v, nu);
	return nu[0] ? NULL : DatumGetTextPP(v[0]);
}
void ap_hyb_store_quals(void *a, SiftHybridSink s, void *sa) { (void) ap_s1_call(239, SIFT_U64_PTR(a), SIFT_U64_PTR(s), SIFT_U64_PTR(sa), 0, 0, 0, 0, 0); }
static void ap_hyb_store_bridge(void *a, const SiftTidBridge *br, SiftHybridSink s, void *sa, SiftHybridStats *st) { (void) ap_s1_call(239, SIFT_U64_PTR(a), SIFT_U64_PTR(br), SIFT_U64_PTR(s), SIFT_U64_PTR(sa), SIFT_U64_PTR(st), 0, 1, 0); }
static void ap_hyb_vis_batch(void *a, const SiftHybridBatch *b, uint64 *l) { (void) ap_s1_call(241, SIFT_U64_PTR(a), SIFT_U64_PTR(b), SIFT_U64_PTR(l), 0, 0, 0, 0, 0); }
static bool ap_hyb_heap_chk(void *a, SiftKey k, bool q) { return ap_s1_call(237, SIFT_U64_PTR(a), k, 0, 0, 0, 0, q, 0) != 0; }
bool ap_hyb_ver_a(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 0, w) != 0; }
bool ap_hyb_ver_b(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 1, w) != 0; }
bool ap_hyb_ver_pt(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 2, w) != 0; }
bool ap_hyb_ver_rest(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 3, w) != 0; }
static bool ap_hyb_next_cand(void *a, SiftKey *k, float4 *s) { return ap_s1_call(240, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 0, 0) != 0; }
static bool ap_hyb_next_hit(void *a, SiftKey *k, float4 *s) { return ap_s1_call(240, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 1, 0) != 0; }
static bool ap_hyb_match_pages(void *a, BlockNumber *b, uint64 *m) { return ap_s1_call(257, SIFT_U64_PTR(a), SIFT_U64_PTR(b), SIFT_U64_PTR(m), 0, 0, 0, 1, 0) != 0; }
static void ap_hyb_row_sink(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(256, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 0, 0); }
void ap_hyb_or_scan(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(256, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 1, 0); }
static void ap_hyb_fold_sink(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(267, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 0, 0); }
void ap_hyb_or_agg(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(267, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 1, 0); }
SiftHybridSink sift_ap_hyb_sink_of(void *sink) { return (SiftHybridSink) sink; }
bool ap_hyb_agg_recheck(void *a, uint64 k) { return ap_hyb_heap_chk(a, k, true); }
static bool ap_hyb_vetted_later(void *a pg_attribute_unused(), SiftKey k pg_attribute_unused(), bool q pg_attribute_unused()) { return true; }
bool ap_hyb_par_sb(void *a, uint32 *lo, uint32 *hi) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(lo), SIFT_U64_PTR(hi), 0, 0, 0, 1, 0) != 0; }
static bool ap_hyb_par_hit(void *a, SiftKey *k, float4 *s) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 2, 0) != 0; }
static void ap_hyb_par_morsel(void *l, const SiftMorsel *m, SiftAggParWorkerStats *s pg_attribute_unused()) { (void) ap_s1_call(266, SIFT_U64_PTR(ap_cur_par_shell), SIFT_U64_PTR(sift_agg_par_local_group(l)), m->first, m->n, 0, 0, 0, 0); }
static bool ap_hyb_iter_page(void *a, BlockNumber *blk, uint64 *m) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(blk), SIFT_U64_PTR(m), 0, 0, 0, 3, 0) != 0; }
static Plan *
ap_hyb_plan_path(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp pg_attribute_unused())
{
	return AP_U2P(ap_s1_call(212, SIFT_U64_PTR(r), SIFT_U64_PTR(rel), SIFT_U64_PTR(b), SIFT_U64_PTR(tl),
							 SIFT_U64_PTR(cl), 0, 0, 0));
}
static Plan *
ap_hyb_agg_plan_path(PlannerInfo *r, RelOptInfo *rel pg_attribute_unused(), CustomPath *b, List *tl,
					 List *cl pg_attribute_unused(), List *cp pg_attribute_unused())
{
	return AP_U2P(ap_s1_call(213, SIFT_U64_PTR(r), SIFT_U64_PTR(b), SIFT_U64_PTR(tl), 0, 0, 0, 0, 0));
}
static const CustomPathMethods ap_hyb_path_methods = {"Sift Hybrid Scan", ap_hyb_plan_path, NULL};
static const CustomPathMethods ap_hyb_agg_path_methods = {"Sift Hybrid Aggregate", ap_hyb_agg_plan_path, NULL};
static bool ap_hyb_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *s pg_attribute_unused()) { return true; }
#define AP_HYB_EXEC_FNS(pfx, b) \
	static TupleTableSlot *pfx##_next(ScanState *ss) { return AP_U2P(ap_s1_call((b) + 1, SIFT_U64_PTR(ss), SIFT_U64_PTR(ss->ss_ScanTupleSlot), 0, 0, 0, 0, 0, 0)); } \
	static void pfx##_begin(CustomScanState *n, EState *e, int f pg_attribute_unused()) { (void) ap_s1_call((b), SIFT_U64_PTR(n), SIFT_U64_PTR(e), 0, 0, 0, 0, 0, 0); } \
	static void pfx##_rescan(CustomScanState *n) { (void) ap_s1_call((b) + 2, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 0, 0); } \
	static void pfx##_end(CustomScanState *n) { (void) ap_s1_call((b) + 3, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 0, 0); } \
	static void pfx##_explain(CustomScanState *n, List *a, ExplainState *e) { (void) ap_s1_call((b) + 4, SIFT_U64_PTR(n), SIFT_U64_PTR(a), SIFT_U64_PTR(e), 0, 0, 0, 0, 0); } \
	static Size pfx##_est(CustomScanState *n, ParallelContext *p) { return (Size) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), 0, 0, 0, 0, 0, 0); } \
	static void pfx##_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), SIFT_U64_PTR(c), 0, 0, 0, 1, 0); } \
	static void pfx##_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), SIFT_U64_PTR(c), 0, 0, 0, 2, 0); } \
	static void pfx##_worker(CustomScanState *n, shm_toc *t pg_attribute_unused(), void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), 0, SIFT_U64_PTR(c), 0, 0, 0, 3, 0); }
AP_HYB_EXEC_FNS(ap_hyb_scan, 250)
AP_HYB_EXEC_FNS(ap_hyb_agg, 260)
static TupleTableSlot *ap_hyb_scan_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_hyb_scan_next, ap_hyb_recheck); }
static void ap_hyb_agg_shut(CustomScanState *n) { (void) ap_s1_call(265, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 4, 0); }
static TupleTableSlot *
ap_hyb_agg_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *s = ExecScan(&n->ss, ap_hyb_agg_next, ap_hyb_recheck);
	MemoryContextSwitchTo(old);
	return s;
}
static const CustomExecMethods ap_hyb_exec_m = {.CustomName = "Sift Hybrid Scan",
												.BeginCustomScan = ap_hyb_scan_begin,
												.ExecCustomScan = ap_hyb_scan_exec,
												.EndCustomScan = ap_hyb_scan_end,
												.ReScanCustomScan = ap_hyb_scan_rescan,
												.ExplainCustomScan = ap_hyb_scan_explain,
												.EstimateDSMCustomScan = ap_hyb_scan_est,
												.InitializeDSMCustomScan = ap_hyb_scan_init_dsm,
												.ReInitializeDSMCustomScan = ap_hyb_scan_reinit_dsm,
												.InitializeWorkerCustomScan = ap_hyb_scan_worker};
static const CustomExecMethods ap_hyb_agg_exec_m = {.CustomName = "Sift Hybrid Aggregate",
													.BeginCustomScan = ap_hyb_agg_begin,
													.ExecCustomScan = ap_hyb_agg_exec,
													.EndCustomScan = ap_hyb_agg_end,
													.ReScanCustomScan = ap_hyb_agg_rescan,
													.ExplainCustomScan = ap_hyb_agg_explain,
													.EstimateDSMCustomScan = ap_hyb_agg_est,
													.InitializeDSMCustomScan = ap_hyb_agg_init_dsm,
													.ReInitializeDSMCustomScan = ap_hyb_agg_reinit_dsm,
													.InitializeWorkerCustomScan = ap_hyb_agg_worker,
													.ShutdownCustomScan = ap_hyb_agg_shut};
SIFT_CSCAN_CREATE_STATE(ap_hyb_create, ApHybShell, ap_hyb_exec_m, NULL)
SIFT_CSCAN_CREATE_STATE(ap_hyb_agg_create, ApHybShell, ap_hyb_agg_exec_m, NULL)
const CustomScanMethods sift_hybrid_plan_methods = {"Sift Hybrid Scan", ap_hyb_create};
const CustomScanMethods sift_hybrid_agg_plan_methods = {"Sift Hybrid Aggregate", ap_hyb_agg_create};
const SiftHybridHeapCheck sift_ap_hyb_vetted_later = ap_hyb_vetted_later;
const SiftHybridHeapCheck sift_ap_hyb_heap_chk = ap_hyb_heap_chk;
const SiftHybridBatchCheck sift_ap_hyb_vis_batch = ap_hyb_vis_batch;
const SiftHybridHitFn sift_ap_hyb_next_hit = ap_hyb_next_hit;
const SiftHybridHitFn sift_ap_hyb_next_cand = ap_hyb_next_cand;
const SiftHybridPageFn sift_ap_hyb_match_pages = ap_hyb_match_pages;
const SiftHybridHitFn sift_ap_hyb_par_hit = ap_hyb_par_hit;
const SiftHybridSink sift_ap_hyb_fold_sink = ap_hyb_fold_sink;
const SiftHybridPageFn sift_ap_hyb_iter_page = ap_hyb_iter_page;
const SiftHybridSink sift_ap_hyb_row_sink = ap_hyb_row_sink;
const SiftHybridSink sift_ap_hyb_or_scan = ap_hyb_or_scan;
const SiftHybridSink sift_ap_hyb_or_agg = ap_hyb_or_agg;
bool (*const sift_ap_hyb_agg_recheck) (void *, uint64) = ap_hyb_agg_recheck;
bool (*const sift_ap_hyb_par_sb) (void *, uint32 *, uint32 *) = ap_hyb_par_sb;
text *(*const sift_ap_hyb_index_text) (void *) = ap_hyb_index_text;
bool (*const sift_ap_hyb_ver_a) (void *, ItemPointer, bool, text **) = ap_hyb_ver_a;
bool (*const sift_ap_hyb_ver_b) (void *, ItemPointer, bool, text **) = ap_hyb_ver_b;
bool (*const sift_ap_hyb_ver_pt) (void *, ItemPointer, bool, text **) = ap_hyb_ver_pt;
bool (*const sift_ap_hyb_ver_rest) (void *, ItemPointer, bool, text **) = ap_hyb_ver_rest;
void *
sift_ap_s1_cb(uint32 idx)
{
	static void *const tbl[] = {
		(void *) &ap_hyb_path_methods, (void *) &ap_hyb_agg_path_methods, (void *) &sift_hybrid_plan_methods, (void *) &sift_hybrid_agg_plan_methods, NULL,
		ap_hyb_ver_a, ap_hyb_ver_b, ap_hyb_ver_pt, ap_hyb_ver_rest, sift_par_next_range, ap_hyb_par_sb,
		[21] = ap_hyb_agg_recheck, ap_hyb_or_agg, ap_hyb_or_scan, ap_hyb_store_quals, ap_hyb_store_bridge, ap_hyb_index_text, ap_hyb_par_morsel
	};
	return idx < lengthof(tbl) ? tbl[idx] : NULL;
}
PlannedStmt *
sift_hybrid_plan_base(SIFT_PLANNER_PARAMS)
{
	SIFT_PLAN_COUNT(plan_passes);
	return ap_prev_hyb_planner_hook ? ap_prev_hyb_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
}
static PlannedStmt *
ap_semi_planner(SIFT_PLANNER_PARAMS)
{
	S1Io		io = {.subject = SIFT_U64_PTR(parse), .input = SIFT_U64_PTR(boundParams)};
	Query	   *alt;
	PlannedStmt *std, *hyb;
	bool		outer;
	sift_ap_s1_call(214, &io);
	alt = AP_U2P(io.out[0]);
	std = io.out[1] ? NULL : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	if (!alt)
		return std;
	outer = ap_semi_planning;
	ap_semi_planning = true;
	PG_TRY();
	{
		hyb = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(alt));
	}
	PG_FINALLY();
	{
		ap_semi_planning = outer;
	}
	PG_END_TRY();
	return ap_s1_call(215, SIFT_U64_PTR(hyb->planTree), SIFT_U64_PTR(std ? std->planTree : NULL), 0, 0, 0, 0, 0, 0) ? hyb : (std ? std : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse)));
}
static void
ap_hyb_pathlist_hook(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (ap_prev_hyb_pathlist_hook)
		ap_prev_hyb_pathlist_hook(r, rel, rti, rte);
	sift_ap_hyb_pathlist(r, rel, rti, rte);
}
static void
ap_hyb_upper_hook(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (ap_prev_hyb_upper_hook)
		ap_prev_hyb_upper_hook(r, s, in, out, ex);
	sift_ap_hyb_upper_paths(r, s, in, out, ex);
}
void
sift_hybrid_init(void)
{
	RegisterCustomScanMethods(&sift_hybrid_plan_methods);
	RegisterCustomScanMethods(&sift_hybrid_agg_plan_methods);
	ap_prev_hyb_planner_hook = planner_hook;
	planner_hook = ap_semi_planner;
	ap_prev_hyb_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = ap_hyb_pathlist_hook;
	ap_prev_hyb_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = ap_hyb_upper_hook;
}
typedef struct ApHybridFields
{
	void	   *rs;
	void	   *rs_owned;
	void	   *iinfo;
	void	   *heapslot;
	void	   *tsch;
	void	   *owner;
	void	   *shape;
	void	   *eng;
	void	   *store;
	void	   *fstats;
	void	   *par;
	void	   *vmbuf;
	void	   *matches;
	void	   *vis;
	void	   *out_tid;
	uint64		sb_pages;
} ApHybridFields;
ApHybridFields sift_ap_hybrid_fields(void *shell);
ApHybridFields
sift_ap_hybrid_fields(void *shell)
{
	ApHybShell *sh = shell;
	return (ApHybridFields) {
		.rs = &sh->rs,
		.rs_owned = &sh->rs_owned,
		.iinfo = &sh->iinfo,
		.heapslot = &sh->heapslot,
		.tsch = &sh->tsch,
		.owner = &sh->owner,
		.shape = &sh->shape,
		.eng = &sh->eng,
		.store = &sh->store,
		.fstats = &sh->fstats,
		.par = &sh->par,
		.vmbuf = &sh->vmbuf,
		.matches = &sh->matches,
		.vis = &sh->vis,
		.out_tid = &sh->out_tid,
		.sb_pages = SIFT_SB_PAGES
	};
}
static void
ap_e_s1_exec(ApStarExec *a)
{
	uint64		sub = a->action;
	void	   *p0 = a->state, *p1 = a->input, *p2 = a->context, *p3 = a->output;
	if (sub == 3)
	{
		SiftStarLazy *lz = (SiftStarLazy *) p0;
		if (a->kind == 7)
			a->action = ItemPointerIsValid((ItemPointerData *) p1) && table_tuple_fetch_row_version(lz->heap, (ItemPointerData *) p1, lz->snapshot, lz->slot);
		else if (a->kind == 10)
			a->kind = ApplySortComparator((Datum) a->value, a->flags != 0, (Datum) a->count, a->size != 0, &lz->tb_ssup[a->limit]);
		else if (a->index == 1)
			a->action = table_scan_getnextslot((TableScanDesc) p0, ForwardScanDirection, (TupleTableSlot *) p1);
		else
		{
			table_endscan((TableScanDesc) p1);
			a->state = ((SiftAggFirstRow *) p0)->qual;
		}
	}
	else if (sub == 4)
	{
		ApHybShell *sh = (ApHybShell *) p0;
		int64		k = a->kind;
		if (k == 0)
		{
			CustomScan *cs = (CustomScan *) sh->css.ss.ps.plan;
			TupleTableSlot *sl = sh->css.ss.ss_ScanTupleSlot;
			uint64 p[24] = {SIFT_U64_PTR(sh->rs),
							SIFT_U64_PTR(cs),
							SIFT_U64_PTR(sh->css.ss.ss_currentRelation),
							SIFT_U64_PTR(sh->css.ss.ps.state),
							SIFT_U64_PTR(cs->custom_private),
							SIFT_U64_PTR(cs->custom_exprs),
							SIFT_U64_PTR(cs->custom_scan_tlist),
							SIFT_U64_PTR(sh->css.ss.ps.state->es_query_cxt),
							SIFT_U64_PTR(&sh->vis),
							SIFT_U64_PTR(&sh->par),
							SIFT_U64_PTR(&sh->matches),
							SIFT_U64_PTR(&sh->pm),
							SIFT_U64_PTR(&sh->stats),
							SIFT_U64_PTR(&sh->out_tid),
							SIFT_U64_PTR(sl),
							SIFT_U64_PTR(sl->tts_values),
							SIFT_U64_PTR(sl->tts_isnull),
							(uint64) sl->tts_tupleDescriptor->natts,
							SIFT_U64_PTR(sh->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory),
							(uint64) (int64) work_mem,
							SIFT_U64_PTR(&sh->a_stats),
							SIFT_U64_PTR(&sh->vmbuf),
							SIFT_U64_PTR(sh->css.ss.ps.state->es_snapshot),
							(uint64) cs->scan.scanrelid | ((uint64) cs->scan.plan.parallel_aware << 32)};
			memcpy(p1, p, sizeof(p));
			a->state = sh->rs;
		}
		else if (k == 8)
		{
			SiftArrQuery *aq = MemoryContextAllocZero((MemoryContext) p1, sizeof(SiftArrQuery));
			sift_phase_visit(sift_resource_id(agg_hybrid_arrays, eval_array_visits, count));
			aq->kind = (SiftArrKind) a->count;
			*a = (ApStarExec) {.state = array_create_iterator(DatumGetArrayTypeP((Datum) a->flags), 0, NULL), .input = aq};
		}
		else if (k == 9 && a->value == 2)
		{
			dsa_area   *dsa = sh->css.ss.ps.state->es_query_dsa;
			dsa_pointer dp;
			if ((Size) a->count > sh->shape.shared_bytes)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("hybrid directory exceeds the reserved parallel layout"),
						 errhint("Set max_parallel_workers_per_gather = 0 for this query.")));
			dp = dsa ? dsa_allocate_extended(dsa, (Size) a->count, DSA_ALLOC_NO_OOM) : InvalidDsaPointer;
			if (DsaPointerIsValid(dp))
			{
				if (a->count > 0 && p1 != NULL)
					memcpy(dsa_get_address(dsa, dp), p1, (Size) a->count);
				a->state = dsa_get_address(dsa, dp);
			}
			a->action = (uint64) dp;
		}
		else if (k == 9 && a->value == 3)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->slot);
			ApHybShell *prev = ap_cur_par_shell;
			bool		got = false;
			ap_cur_par_shell = sh;
			PG_TRY();
			{
				got = sift_agg_par_next((SiftAggParRun *) p3, ((TupleTableSlot *) p2)->tts_values, ((TupleTableSlot *) p2)->tts_isnull);
			}
			PG_CATCH();
			{
				ap_cur_par_shell = prev;
				MemoryContextSwitchTo(old);
				PG_RE_THROW();
			}
			PG_END_TRY();
			ap_cur_par_shell = prev;
			MemoryContextSwitchTo(old);
			a->state = p3;
			a->action = got;
		}
		else if (k == 10 && a->value == 8)
			a->action = IsMVCCSnapshot(sh->css.ss.ps.state->es_snapshot) && VM_ALL_VISIBLE((Relation) p1, (BlockNumber) a->size, &sh->vmbuf);
	}
}
AP_PG_CALL(sift_ap_star_exec, (ApStarExec *a, SiftErrBuf *err), ap_e_s1_exec(a))

