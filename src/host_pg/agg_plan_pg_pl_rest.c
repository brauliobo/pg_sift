/*
 * host_pg/agg_plan_pg_pl_rest.c - Thin PostgreSQL AST/Plan/Path/Catalog leaf
 * primitives and required C hooks for Wave-32 Slice 6 (`agg_plan_pl_rest_ffi`).
 *
 * All planner orchestration, rewrites, path building, cost selection, and AST
 * walks run in Rust (`sift-ffi::agg_plan_pl_rest_ffi`, `sift-planner`,
 * `sift-cost`, `sift-plan-ir`). Every throwing PG/C API call runs inside
 * `SIFT_HOST_TRY` so no `siglongjmp` ever unwinds across a Rust stack frame.
 */
/* check-memory: allow-allocs planner AST/path nodes live in the statement planner context */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "access/transam.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "common/hashfn.h"
#include "datatype/timestamp.h"
#include "mb/pg_wchar.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/placeholder.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_clause.h"
#include "parser/parse_coerce.h"
#include "parser/parse_func.h"
#include "parser/parse_oper.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/snapmgr.h"
#include "utils/spccache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/budget.h"
#include "agg/cost/card.h"
#include "agg/filter/pg.h"
#include "agg/group/topk.h"
#include "agg/join/push.h"
#include "agg/plan/ast.h"
#include "agg/plan/date_shift.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/rewrite.h"
#include "agg/qual/bqual.h"
#include "agg/qual/pg.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "host_pg/ffi_pg.h"

#ifdef SIFT_TESTING
#include <time.h>
#include "fmgr.h"
#include "tcop/tcopprot.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#endif

extern void sift_pt_list_dispatch(uint64 a, uint64 b, uint64 c, int d, uint64 *out);
extern SiftStatus sift_rs_pl_rest_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_rest_order_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte, SiftErrBuf *err);
extern bool sift_rs_pl_rest_ds_has_var(const AggPlan *p, const Expr *e);
extern void sift_rs_pl_rest_ds_add_var(AggPlan *p, Expr *e);
void sift_pl_node_get(uint32 op, uint64 a, uint64 b, uint64 *out);
void sift_pl_node_set(uint32 op, uint64 a, uint64 b, uint64 c, uint64 d);
SiftStatus sift_pl_pg_try(uint32 op, const uint64 *a, int na, uint64 *out, SiftErrBuf *err);
SiftStatus sift_pl_try_fn(uint32 sig, void *fn, const uint64 *a, int na, uint64 *out, SiftErrBuf *err);

#define P(i) ((void *) (uintptr_t) a[(i)])
#define V0(expr) ((expr), (uint64) 0)

static inline uint64
f64_bits(double v)
{
	uint64		u = 0;

	memcpy(&u, &v, sizeof(u));
	return u;
}

static inline double
bits_f64(uint64 u)
{
	double		v = 0.0;

	memcpy(&v, &u, sizeof(v));
	return v;
}

static inline uint64
o2(uint64 *o, uint64 v0, uint64 v1)
{
	o[0] = v0;
	o[1] = v1;
	return v0;
}

static inline uint64
o3(uint64 *o, uint64 v0, uint64 v1, uint64 v2)
{
	o[0] = v0;
	o[1] = v1;
	o[2] = v2;
	return v0;
}

static inline uint64
o4(uint64 *o, uint64 v0, uint64 v1, uint64 v2, uint64 v3)
{
	o[0] = v0;
	o[1] = v1;
	o[2] = v2;
	o[3] = v3;
	return v0;
}

#define PL_JC(jt) ((uint64) ((jt) == JOIN_INNER ? 0 : (jt) == JOIN_LEFT ? 1 : (jt) == JOIN_FULL ? 2 : (jt) == JOIN_RIGHT ? 3 : 9))
#define PL_SC(st) ((uint64) ((st) == EXISTS_SUBLINK ? 0 : (st) == ALL_SUBLINK ? 1 : (st) == ANY_SUBLINK ? 2 : (st) == EXPR_SUBLINK ? 3 : (st) == ARRAY_SUBLINK ? 4 : (st) == CTE_SUBLINK ? 5 : 9))

/* ---- 1. Required PG Hooks & C Callback Trampolines ---- */

static Plan *
sift_agg_plan_path_c(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_pl_rest_plan_path(root, rel, best, tlist, clauses, custom_plans, &res, &_sift_eb));
	return res;
}

const CustomPathMethods sift_agg_group_path_methods = {"Sift Aggregate", sift_agg_plan_path_c, NULL};
static set_rel_pathlist_hook_type prev_pathlist_hook;

static void
order_pathlist_c(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	SIFT_RS_CALL(NULL, sift_rs_pl_rest_order_pathlist(root, rel, rti, rte, &_sift_eb));
}

void
sift_agg_order_init(void)
{
	prev_pathlist_hook = set_rel_pathlist_hook;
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

typedef struct PlReplCx
{
	const uint64 *vals;
	int			idx;
	int			len;
} PlReplCx;

static bool
pl_collect_child(Node *n, List **out)
{
	*out = lappend(*out, n);
	return false;
}

static Node *
pl_collect_mut_child(Node *n, List **out)
{
	*out = lappend(*out, n);
	return n;
}

static Node *
pl_replace_child(Node *n, PlReplCx *cx)
{
	return cx->idx < cx->len ? (Node *) (uintptr_t) cx->vals[cx->idx++] : n;
}

static int
pl_total_cost_order(const ListCell *a, const ListCell *b)
{
	return compare_path_costs(lfirst(a), lfirst(b), TOTAL_COST);
}

typedef struct PlTagEnt
{
	NodeTag		t;
	uint8		c;
} PlTagEnt;

static uint64
pl_tag_code(const Node *n)
{
	static const PlTagEnt tbl[] = {
		{T_Query, 1}, {T_RangeTblEntry, 2}, {T_RangeTblRef, 3}, {T_FromExpr, 4}, {T_JoinExpr, 5}, {T_SetOperationStmt, 6}, {T_CommonTableExpr, 7}, {T_TargetEntry, 8},
		{T_SortGroupClause, 9}, {T_Var, 10}, {T_Const, 11}, {T_Param, 12}, {T_RelabelType, 13}, {T_OpExpr, 14}, {T_FuncExpr, 15}, {T_BoolExpr, 16},
		{T_BooleanTest, 17}, {T_NullTest, 18}, {T_CaseExpr, 19}, {T_CaseWhen, 20}, {T_CoalesceExpr, 21}, {T_NullIfExpr, 22}, {T_DistinctExpr, 23}, {T_RowCompareExpr, 24},
		{T_ScalarArrayOpExpr, 25}, {T_SubLink, 26}, {T_SubPlan, 27}, {T_Aggref, 28}, {T_WindowFunc, 29}, {T_WindowClause, 30}, {T_PlaceHolderVar, 31}, {T_List, 32},
		{T_ArrayExpr, 33}, {T_CollateExpr, 34}, {T_GroupingFunc, 35}, {T_JsonExpr, 36}, {T_CustomScan, 37}, {T_Append, 38}, {T_MergeAppend, 39}, {T_SubqueryScan, 40},
		{T_NestLoop, 41}, {T_Material, 42}, {T_Memoize, 43}, {T_Result, 44}, {T_Sort, 45}, {T_Unique, 46}, {T_Agg, 47}, {T_Hash, 48},
		{T_Limit, 49}, {T_CteScan, 50}, {T_CustomPath, 51}, {T_ProjectionPath, 52}, {T_WindowAggPath, 53}, {T_SubqueryScanPath, 54}, {T_SortPath, 55}, {T_IncrementalSortPath, 56},
		{T_GatherPath, 57}, {T_GatherMergePath, 58}, {T_AggPath, 59}, {T_GroupPath, 60}, {T_GroupingSetsPath, 61}, {T_NestPath, 62}, {T_MergePath, 63}, {T_HashPath, 64},
		{T_AppendPath, 65}, {T_MergeAppendPath, 66}, {T_MaterialPath, 67}, {T_MemoizePath, 68}, {T_UniquePath, 69}, {T_LimitPath, 70}, {T_LockRowsPath, 71}, {T_RowExpr, 72},
		{T_MinMaxExpr, 73}, {T_CoerceViaIO, 74}, {T_AlternativeSubPlan, 75}, {T_SeqScan, 81}, {T_SampleScan, 82}, {T_IndexScan, 83}, {T_IndexOnlyScan, 84}, {T_BitmapHeapScan, 85},
		{T_TidScan, 86}, {T_TidRangeScan, 87}, {T_ForeignScan, 88}
	};

	if (n == NULL)
		return 0;
	for (size_t i = 0; i < lengthof(tbl); i++)
		if (nodeTag(n) == tbl[i].t)
			return tbl[i].c;
	return 99;
}

/* ---- 2. Pure Non-Throwing PG Struct Field Getters ---- */

static uint64
pl_get_query_rte(uint32 op, const void *p, uint64 b, uint64 *out)
{
	if (op == 1)
	{
		const Query *q = p;
		uint64		f;

		if (b > 0)
			return b == 1 ? o4(out, SIFT_U64_PTR(q->groupClause), SIFT_U64_PTR(q->groupingSets), SIFT_U64_PTR(q->havingQual), SIFT_U64_PTR(q->setOperations)) :
				b == 2 ? o4(out, SIFT_U64_PTR(q->distinctClause), SIFT_U64_PTR(q->sortClause), SIFT_U64_PTR(q->limitCount), SIFT_U64_PTR(q->limitOffset)) :
				b == 3 ? o4(out, SIFT_U64_PTR(q->cteList), SIFT_U64_PTR(q->windowClause), SIFT_U64_PTR(q->rteperminfos), q->queryId) :
				o3(out, (uint64) q->querySource, (uint64) (int64) q->stmt_location, (uint64) (int64) q->stmt_len);
		f = ((uint64) (q->commandType == CMD_SELECT) << 0) | ((uint64) q->hasAggs << 1) | ((uint64) q->hasSubLinks << 2) |
			((uint64) q->hasWindowFuncs << 3) | ((uint64) q->hasTargetSRFs << 4) | ((uint64) q->hasDistinctOn << 5) |
			((uint64) q->hasModifyingCTE << 6) | ((uint64) q->hasRowSecurity << 7) | ((uint64) (q->setOperations != NULL) << 8) |
			((uint64) (q->groupClause != NIL) << 9) | ((uint64) (q->groupingSets != NIL) << 10) | ((uint64) (q->havingQual != NULL) << 11) |
			((uint64) (q->distinctClause != NIL) << 12) | ((uint64) (q->sortClause != NIL) << 13) | ((uint64) (q->limitCount != NULL) << 14) |
			((uint64) (q->limitOffset != NULL) << 15) | ((uint64) (q->cteList != NIL) << 16) | ((uint64) (q->rowMarks != NIL) << 17) |
			((uint64) (q->limitOption == LIMIT_OPTION_COUNT) << 18) | ((uint64) (q->limitOption == LIMIT_OPTION_WITH_TIES) << 19) |
			((uint64) q->groupDistinct << 20) | ((uint64) q->canSetTag << 21) | ((uint64) (q->rteperminfos != NIL) << 22);
#if PG_VERSION_NUM >= 180000
		f |= ((uint64) q->hasGroupRTE << 23);
#endif
		return o4(out, f, SIFT_U64_PTR(q->rtable), SIFT_U64_PTR(q->jointree), SIFT_U64_PTR(q->targetList));
	}
	{
		const RangeTblEntry *r = p;
		uint64		ge = 0, gep = 0;

#if PG_VERSION_NUM >= 180000
		ge = SIFT_U64_PTR(r->groupexprs);
		gep = SIFT_U64_PTR(&((RangeTblEntry *) unconstify(void *, p))->groupexprs);
#endif
		if (b > 0)
			return b == 1 ? o4(out, SIFT_U64_PTR(r->subquery), SIFT_U64_PTR(r->ctename), SIFT_U64_PTR(r->alias ? r->alias->aliasname : NULL), SIFT_U64_PTR(r->values_lists)) :
				b == 2 ? o4(out, SIFT_U64_PTR(r->joinaliasvars), SIFT_U64_PTR(r->functions), ge, PL_JC(r->jointype)) :
				b == 3 ? o4(out, SIFT_U64_PTR(r->coltypes), SIFT_U64_PTR(r->coltypmods), SIFT_U64_PTR(r->colcollations), SIFT_U64_PTR(r->eref)) :
				o4(out, (uint64) r->joinmergedcols | ((uint64) (r->alias != NULL) << 32), SIFT_U64_PTR(r->joinleftcols), SIFT_U64_PTR(r->eref ? r->eref->colnames : NULL), b == 5 ? gep : SIFT_U64_PTR(r->eref ? r->eref->aliasname : NULL));
		{
			uint64		rk = r->rtekind == RTE_RELATION ? 1 : r->rtekind == RTE_SUBQUERY ? 2 : r->rtekind == RTE_JOIN ? 3 :
				r->rtekind == RTE_FUNCTION ? 4 : r->rtekind == RTE_VALUES ? 5 : r->rtekind == RTE_CTE ? 6 : 0;

#if PG_VERSION_NUM >= 180000
			if (r->rtekind == RTE_GROUP)
				rk = 7;
#endif
			return o4(out, rk | ((uint64) (uint8) r->relkind << 8) | ((uint64) r->inh << 16) | ((uint64) r->lateral << 17) |
					  ((uint64) r->security_barrier << 18) | ((uint64) r->self_reference << 19) | ((uint64) (r->tablesample != NULL) << 20) |
					  ((uint64) (r->securityQuals != NIL) << 21) | ((uint64) r->inFromCl << 22) | ((uint64) r->funcordinality << 23),
					  r->relid, r->ctelevelsup, r->perminfoindex);
		}
	}
}

static uint64
pl_get_planner_path(uint32 op, const void *p, uint64 b, uint64 *out)
{
	if (op == 47)
	{
		const PlannerInfo *r = p;

		return b == 0 ? o4(out, SIFT_U64_PTR(r->parse), SIFT_U64_PTR(r->parent_root), SIFT_U64_PTR(r->processed_groupClause), SIFT_U64_PTR(r->processed_tlist)) :
			b == 1 ? o4(out, SIFT_U64_PTR(r->eq_classes), SIFT_U64_PTR(r->all_baserels), SIFT_U64_PTR(r->all_query_rels), SIFT_U64_PTR(r->join_info_list)) :
			b == 2 ? o4(out, SIFT_U64_PTR(r->group_pathkeys), SIFT_U64_PTR(r->sort_pathkeys), SIFT_U64_PTR(r->distinct_pathkeys), SIFT_U64_PTR(r->window_pathkeys)) :
			b == 3 ? o4(out, SIFT_U64_PTR(r->query_pathkeys), SIFT_U64_PTR(r->placeholder_list), SIFT_U64_PTR(r->init_plans), SIFT_U64_PTR(r->plan_params)) :
			b == 4 ? o4(out, (uint64) (uint32) r->simple_rel_array_size | ((uint64) (uint32) r->numOrderedAggs << 32), (uint64) r->hasPseudoConstantQuals | ((uint64) r->query_level << 8), SIFT_U64_PTR(r->glob->subplans), SIFT_U64_PTR(r->glob->relationOids)) :
			b == 5 ? o3(out, f64_bits(r->limit_tuples), f64_bits(r->tuple_fraction), SIFT_U64_PTR(r->append_rel_list)) :
			b < 200 ? SIFT_U64_PTR(r->upper_targets[b - 100]) :
			b < 100000 ? ((int) (b - 1000) < r->simple_rel_array_size ? SIFT_U64_PTR(r->simple_rel_array[b - 1000]) : 0) :
			SIFT_U64_PTR(r->append_rel_array[b - 100000]);
	}
	if (op == 48)
	{
		RelOptInfo *r = unconstify(RelOptInfo *, (const RelOptInfo *) p);

		return b == 0 ? o4(out, (uint64) r->relid | ((uint64) r->reloptkind << 16) | ((uint64) r->rtekind << 24) | ((uint64) (uint16) r->max_attr << 32) | ((uint64) IS_DUMMY_REL(r) << 48) | ((uint64) IS_SIMPLE_REL(r) << 49), SIFT_U64_PTR(r->relids), SIFT_U64_PTR(r->notnullattnums), SIFT_U64_PTR(r->baserestrictinfo)) :
			b == 1 ? o4(out, SIFT_U64_PTR(r->indexlist), SIFT_U64_PTR(r->joininfo), SIFT_U64_PTR(r->pathlist), SIFT_U64_PTR(r->cheapest_total_path)) :
			b == 2 ? o4(out, SIFT_U64_PTR(r->reltarget), r->reltarget ? SIFT_U64_PTR(r->reltarget->exprs) : 0, (uint64) (r->reltarget ? (uint32) r->reltarget->width : 0) | ((uint64) r->reltablespace << 32), (uint64) r->pages) :
			b == 3 ? o4(out, f64_bits(r->rows), f64_bits(r->tuples), r->reltarget ? f64_bits(r->reltarget->cost.startup) : 0, r->reltarget ? f64_bits(r->reltarget->cost.per_tuple) : 0) :
			b == 4 ? o4(out, SIFT_U64_PTR(r->part_rels), SIFT_U64_PTR(r->live_parts), SIFT_U64_PTR(r->part_scheme), SIFT_U64_PTR(r->subroot)) :
			b == 5 ? o3(out, SIFT_U64_PTR(r->lateral_relids), SIFT_U64_PTR(r->top_parent_relids), r->part_scheme ? (uint64) r->part_scheme->partnatts : 0) :
			b < 10000 ? SIFT_U64_PTR(r->part_rels[b - 100]) :
			o3(out, SIFT_U64_PTR(r->partexprs[b - 10000]), r->part_scheme->partopfamily[b - 10000], r->part_scheme->partcollation[b - 10000]);
	}
	{
		const Path *pt = p;

		if (b != 2)
			return b == 0 ? o4(out, (uint64) pt->pathtype | ((uint64) pt->parallel_aware << 16) | ((uint64) pt->parallel_safe << 17) | ((uint64) (pt->param_info == NULL) << 18), SIFT_U64_PTR(pt->parent), SIFT_U64_PTR(pt->pathtarget), SIFT_U64_PTR(pt->pathkeys)) :
				b == 1 ? o4(out, f64_bits(pt->rows), f64_bits(pt->startup_cost), f64_bits(pt->total_cost), SIFT_U64_PTR(PATH_REQ_OUTER(pt))) :
				o2(out, SIFT_U64_PTR(((const PathTarget *) p)->exprs), (uint64) (uint32) ((const PathTarget *) p)->width);
		switch (nodeTag(pt))
		{
			case T_CustomPath: return o4(out, SIFT_U64_PTR(((const CustomPath *) pt)->custom_paths), SIFT_U64_PTR(((const CustomPath *) pt)->methods), SIFT_U64_PTR(((const CustomPath *) pt)->custom_private), ((const CustomPath *) pt)->flags);
			case T_NestPath:
			case T_MergePath:
			case T_HashPath: return o2(out, SIFT_U64_PTR(((const JoinPath *) pt)->outerjoinpath), SIFT_U64_PTR(((const JoinPath *) pt)->innerjoinpath));
			case T_AppendPath: return SIFT_U64_PTR(((const AppendPath *) pt)->subpaths);
			case T_MergeAppendPath: return SIFT_U64_PTR(((const MergeAppendPath *) pt)->subpaths);
			case T_SortPath:
			case T_IncrementalSortPath: return SIFT_U64_PTR(((const SortPath *) pt)->subpath);
			case T_ProjectionPath: return SIFT_U64_PTR(((const ProjectionPath *) pt)->subpath);
			case T_MaterialPath: return SIFT_U64_PTR(((const MaterialPath *) pt)->subpath);
			case T_MemoizePath: return SIFT_U64_PTR(((const MemoizePath *) pt)->subpath);
			case T_UniquePath: return SIFT_U64_PTR(((const UniquePath *) pt)->subpath);
			case T_SubqueryScanPath: return SIFT_U64_PTR(((const SubqueryScanPath *) pt)->subpath);
			case T_LimitPath: return SIFT_U64_PTR(((const LimitPath *) pt)->subpath);
			case T_LockRowsPath: return SIFT_U64_PTR(((const LockRowsPath *) pt)->subpath);
			case T_AggPath: return o2(out, SIFT_U64_PTR(((const AggPath *) pt)->subpath), f64_bits(((const AggPath *) pt)->numGroups));
			case T_GroupPath: return SIFT_U64_PTR(((const GroupPath *) pt)->subpath);
			case T_GroupingSetsPath: return o3(out, SIFT_U64_PTR(((const GroupingSetsPath *) pt)->subpath), (uint64) ((const GroupingSetsPath *) pt)->aggstrategy, SIFT_U64_PTR(((const GroupingSetsPath *) pt)->rollups));
			case T_WindowAggPath: return o2(out, SIFT_U64_PTR(((const WindowAggPath *) pt)->subpath), SIFT_U64_PTR(((const WindowAggPath *) pt)->winclause));
			case T_GatherMergePath: return SIFT_U64_PTR(((const GatherMergePath *) pt)->subpath);
			default: return 0;
		}
	}
}

static uint64
pl_node_get_body(uint32 op, uint64 a, uint64 b, uint64 *out)
{
	const void *p = (const void *) (uintptr_t) a;

	switch (op)
	{
		case 0: return pl_tag_code((const Node *) p);
		case 1:
		case 2: return pl_get_query_rte(op, p, b, out);
		case 11: return b == 1 ? o4(out, (uint64) (int64) ((const Var *) p)->vartypmod, SIFT_U64_PTR(((const Var *) p)->varnullingrels), ((const Var *) p)->varnosyn, (uint64) (int64) ((const Var *) p)->location) : o4(out, ((const Var *) p)->varno, (uint64) (int64) ((const Var *) p)->varattno, (uint64) ((const Var *) p)->varlevelsup | ((uint64) ((const Var *) p)->vartype << 32), (uint64) ((const Var *) p)->varcollid | ((uint64) (!bms_is_empty(((const Var *) p)->varnullingrels)) << 32));
		case 13: return o4(out, ((const Const *) p)->consttype, (uint64) (int64) ((const Const *) p)->consttypmod, (uint64) ((const Const *) p)->constcollid | ((uint64) ((const Const *) p)->constisnull << 32) | ((uint64) ((const Const *) p)->constbyval << 33) | ((uint64) (uint16) ((const Const *) p)->constlen << 40), (uint64) ((const Const *) p)->constvalue);
		case 14: return o4(out, ((const OpExpr *) p)->opno, ((const OpExpr *) p)->opfuncid, (uint64) ((const OpExpr *) p)->opresulttype | ((uint64) ((const OpExpr *) p)->inputcollid << 32), b == 1 ? ((const OpExpr *) p)->opretset : SIFT_U64_PTR(((const OpExpr *) p)->args));
		case 15: return o4(out, ((const FuncExpr *) p)->funcid, ((const FuncExpr *) p)->funcresulttype, ((const FuncExpr *) p)->inputcollid, SIFT_U64_PTR(((const FuncExpr *) p)->args));
		case 16: return o2(out, ((const BoolExpr *) p)->boolop == AND_EXPR ? 0 : ((const BoolExpr *) p)->boolop == OR_EXPR ? 1 : 2, SIFT_U64_PTR(((const BoolExpr *) p)->args));
		case 17: return o2(out, (uint64) ((const BooleanTest *) p)->booltesttype, SIFT_U64_PTR(((const BooleanTest *) p)->arg));
		case 18: return o3(out, ((const NullTest *) p)->nulltesttype == IS_NULL ? 0 : 1, SIFT_U64_PTR(((const NullTest *) p)->arg), ((const NullTest *) p)->argisrow);
		case 19: return o4(out, PL_SC(((const SubLink *) p)->subLinkType), SIFT_U64_PTR(((const SubLink *) p)->testexpr), SIFT_U64_PTR(((const SubLink *) p)->subselect), (uint64) (int64) ((const SubLink *) p)->location);
		case 20: return b == 1 ? o4(out, SIFT_U64_PTR(((const Aggref *) p)->aggargtypes), SIFT_U64_PTR(((const Aggref *) p)->aggdistinct), SIFT_U64_PTR(((const Aggref *) p)->aggorder), (uint64) ((const Aggref *) p)->agglevelsup | ((uint64) (((const Aggref *) p)->aggkind != AGGKIND_NORMAL) << 16) | ((uint64) ((const Aggref *) p)->aggstar << 24) | ((uint64) ((const Aggref *) p)->aggvariadic << 25) | ((uint64) (((const Aggref *) p)->aggdirectargs != NIL) << 26) | ((uint64) (uint8) ((const Aggref *) p)->aggkind << 32)) : b == 2 ? o3(out, SIFT_U64_PTR(((const Aggref *) p)->aggdirectargs), (uint64) (int64) ((const Aggref *) p)->location, (uint64) (uint32) ((const Aggref *) p)->aggno) : o4(out, (uint64) ((const Aggref *) p)->aggfnoid | ((uint64) ((const Aggref *) p)->aggtype << 32), (uint64) ((const Aggref *) p)->aggcollid | ((uint64) ((const Aggref *) p)->inputcollid << 32), SIFT_U64_PTR(((const Aggref *) p)->args), SIFT_U64_PTR(((const Aggref *) p)->aggfilter));
		case 23: return o4(out, PL_JC(((const JoinExpr *) p)->jointype) | ((uint64) ((const JoinExpr *) p)->rtindex << 32), SIFT_U64_PTR(((const JoinExpr *) p)->larg), SIFT_U64_PTR(((const JoinExpr *) p)->rarg), SIFT_U64_PTR(((const JoinExpr *) p)->quals));
		case 24: return o2(out, SIFT_U64_PTR(((const FromExpr *) p)->fromlist), SIFT_U64_PTR(((const FromExpr *) p)->quals));
		case 25: return ((const RangeTblRef *) p)->rtindex;
		case 26: return b == 1 ? o3(out, SIFT_U64_PTR(((const SetOperationStmt *) p)->colTypmods), SIFT_U64_PTR(((const SetOperationStmt *) p)->colCollations), SIFT_U64_PTR(((const SetOperationStmt *) p)->groupClauses)) : o4(out, (uint64) (((const SetOperationStmt *) p)->op == SETOP_UNION) | ((uint64) ((const SetOperationStmt *) p)->all << 8), SIFT_U64_PTR(((const SetOperationStmt *) p)->larg), SIFT_U64_PTR(((const SetOperationStmt *) p)->rarg), SIFT_U64_PTR(((const SetOperationStmt *) p)->colTypes));
		case 28: return o4(out, SIFT_U64_PTR(((const TargetEntry *) p)->expr), (uint64) (int64) ((const TargetEntry *) p)->resno, (uint64) ((const TargetEntry *) p)->ressortgroupref | ((uint64) ((const TargetEntry *) p)->resjunk << 32), SIFT_U64_PTR(((const TargetEntry *) p)->resname));
		case 29: return o4(out, ((const SortGroupClause *) p)->tleSortGroupRef, ((const SortGroupClause *) p)->eqop, ((const SortGroupClause *) p)->sortop, (uint64) ((const SortGroupClause *) p)->nulls_first | ((uint64) ((const SortGroupClause *) p)->hashable << 1));
		case 30: return o4(out, SIFT_U64_PTR(((const CommonTableExpr *) p)->ctename), SIFT_U64_PTR(((const CommonTableExpr *) p)->ctequery), (uint64) (((const CommonTableExpr *) p)->ctematerialized == CTEMaterializeAlways ? 1 : ((const CommonTableExpr *) p)->ctematerialized == CTEMaterializeNever ? 2 : 0) | ((uint64) ((const CommonTableExpr *) p)->cterecursive << 8), (uint64) (int64) ((const CommonTableExpr *) p)->cterefcount);
		case 31: return o3(out, ((const Param *) p)->paramkind == PARAM_EXTERN ? 0 : ((const Param *) p)->paramkind == PARAM_EXEC ? 1 : ((const Param *) p)->paramkind == PARAM_SUBLINK ? 2 : 9, (uint64) (int64) ((const Param *) p)->paramid, ((const Param *) p)->paramtype);
		case 32: return b == 1 ? o4(out, SIFT_U64_PTR(((const CoerceViaIO *) p)->arg), ((const CoerceViaIO *) p)->resulttype, 0, ((const CoerceViaIO *) p)->resultcollid) : o4(out, SIFT_U64_PTR(((const RelabelType *) p)->arg), ((const RelabelType *) p)->resulttype, (uint64) (int64) ((const RelabelType *) p)->resulttypmod, ((const RelabelType *) p)->resultcollid);
		case 33: return o4(out, SIFT_U64_PTR(((const CaseExpr *) p)->arg), SIFT_U64_PTR(((const CaseExpr *) p)->args), SIFT_U64_PTR(((const CaseExpr *) p)->defresult), (uint64) ((const CaseExpr *) p)->casetype | ((uint64) ((const CaseExpr *) p)->casecollid << 32));
		case 34: return o2(out, SIFT_U64_PTR(((const CaseWhen *) p)->expr), SIFT_U64_PTR(((const CaseWhen *) p)->result));
		case 35: return IsA(p, ArrayExpr) ? o3(out, SIFT_U64_PTR(((const ArrayExpr *) p)->elements), ((const ArrayExpr *) p)->element_typeid, ((const ArrayExpr *) p)->multidims) : IsA(p, RowExpr) ? SIFT_U64_PTR(((const RowExpr *) p)->args) : IsA(p, CollateExpr) ? SIFT_U64_PTR(((const CollateExpr *) p)->arg) : IsA(p, CoalesceExpr) ? SIFT_U64_PTR(((const CoalesceExpr *) p)->args) : IsA(p, NullIfExpr) ? SIFT_U64_PTR(((const NullIfExpr *) p)->args) : 0;
		case 36: return o4(out, IsA(p, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) p)->opno : ((const DistinctExpr *) p)->opno, IsA(p, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) p)->inputcollid : ((const DistinctExpr *) p)->inputcollid, SIFT_U64_PTR(IsA(p, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) p)->args : ((const DistinctExpr *) p)->args), IsA(p, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) p)->useOr : 0);
		case 37: return b == 1 ? SIFT_U64_PTR(((const RowCompareExpr *) p)->inputcollids) : o4(out, ROWCMP_KIND((const RowCompareExpr *) p) == ROWCMP_LT ? 1 : ROWCMP_KIND((const RowCompareExpr *) p) == ROWCMP_LE ? 2 : ROWCMP_KIND((const RowCompareExpr *) p) == ROWCMP_GT ? 3 : ROWCMP_KIND((const RowCompareExpr *) p) == ROWCMP_GE ? 4 : 0, SIFT_U64_PTR(((const RowCompareExpr *) p)->opfamilies), SIFT_U64_PTR(((const RowCompareExpr *) p)->largs), SIFT_U64_PTR(((const RowCompareExpr *) p)->rargs));
		case 38: return o4(out, SIFT_U64_PTR(((const PlaceHolderVar *) p)->phexpr), SIFT_U64_PTR(((const PlaceHolderVar *) p)->phrels), SIFT_U64_PTR(((const PlaceHolderVar *) p)->phnullingrels), ((const PlaceHolderVar *) p)->phlevelsup);
		case 39: return b == 1 ? o3(out, ((const WindowFunc *) p)->wincollid, ((const WindowFunc *) p)->inputcollid, (uint64) (int64) ((const WindowFunc *) p)->location) : o4(out, (uint64) ((const WindowFunc *) p)->winfnoid | ((uint64) ((const WindowFunc *) p)->wintype << 32), (uint64) ((const WindowFunc *) p)->winref | ((uint64) ((const WindowFunc *) p)->winagg << 32) | ((uint64) ((const WindowFunc *) p)->winstar << 33), SIFT_U64_PTR(((const WindowFunc *) p)->args), SIFT_U64_PTR(((const WindowFunc *) p)->aggfilter));
		case 40: return b == 1 ? o2(out, SIFT_U64_PTR(((const WindowClause *) p)->startOffset), SIFT_U64_PTR(((const WindowClause *) p)->endOffset)) : o4(out, (uint64) ((const WindowClause *) p)->winref | ((uint64) (uint32) ((const WindowClause *) p)->frameOptions << 32), SIFT_U64_PTR(((const WindowClause *) p)->partitionClause), SIFT_U64_PTR(((const WindowClause *) p)->orderClause), (uint64) (((const WindowClause *) p)->startOffset != NULL) | ((uint64) (((const WindowClause *) p)->endOffset != NULL) << 1));
		case 41: return o4(out, INTERVAL_NOT_FINITE(DatumGetIntervalP(((const Const *) p)->constvalue)), (uint64) (int64) DatumGetIntervalP(((const Const *) p)->constvalue)->month, (uint64) (int64) DatumGetIntervalP(((const Const *) p)->constvalue)->day, (uint64) DatumGetIntervalP(((const Const *) p)->constvalue)->time);
		case 42: return b == 1 ? o4(out, SIFT_U64_PTR(((const SubPlan *) p)->testexpr), SIFT_U64_PTR(((const SubPlan *) p)->args), SIFT_U64_PTR(((const SubPlan *) p)->setParam), f64_bits(((const SubPlan *) p)->startup_cost)) : b == 2 ? f64_bits(((const SubPlan *) p)->per_call_cost) : o4(out, PL_SC(((const SubPlan *) p)->subLinkType), (uint64) (int64) ((const SubPlan *) p)->plan_id, SIFT_U64_PTR(((const SubPlan *) p)->plan_name), ((const SubPlan *) p)->useHashTable);
		case 43: return o3(out, (uint64) ((const SpecialJoinInfo *) p)->ojrelid | (PL_JC(((const SpecialJoinInfo *) p)->jointype) << 32), SIFT_U64_PTR(((const SpecialJoinInfo *) p)->min_lefthand), SIFT_U64_PTR(((const SpecialJoinInfo *) p)->min_righthand));
		case 44: return o4(out, SIFT_U64_PTR(((const RestrictInfo *) p)->clause), (uint64) ((const RestrictInfo *) p)->pseudoconstant | ((uint64) ((const RestrictInfo *) p)->is_pushed_down << 1) | ((uint64) ((const RestrictInfo *) p)->security_level << 8), SIFT_U64_PTR(((const RestrictInfo *) p)->outer_relids), SIFT_U64_PTR(((const RestrictInfo *) p)->clause_relids));
		case 45: return b == 0 ? o2(out, SIFT_U64_PTR(((const GroupingFunc *) p)->refs), ((const GroupingFunc *) p)->agglevelsup) : b == 1 ? o3(out, SIFT_U64_PTR(((const JsonExpr *) p)->formatted_expr), SIFT_U64_PTR(((const JsonExpr *) p)->path_spec), SIFT_U64_PTR(((const JsonExpr *) p)->passing_values)) : b == 2 ? o4(out, ((const JsonExpr *) p)->on_empty != NULL, ((const JsonExpr *) p)->on_empty ? SIFT_U64_PTR(((const JsonExpr *) p)->on_empty->expr) : 0, ((const JsonExpr *) p)->on_error != NULL, ((const JsonExpr *) p)->on_error ? SIFT_U64_PTR(((const JsonExpr *) p)->on_error->expr) : 0) : b == 3 ? SIFT_U64_PTR(((const RangeTblFunction *) p)->funcexpr) : b == 4 ? SIFT_U64_PTR(((const AlternativeSubPlan *) p)->subplans) : b == 5 ? (uint64) ((const PlannerParamItem *) p)->paramId : b == 6 ? SIFT_U64_PTR(strVal(unconstify(void *, p))) : SIFT_U64_PTR(((const GroupPathExtraData *) p)->havingQual);
		case 46: return b == 0 ? o4(out, (uint64) ((const EquivalenceClass *) p)->ec_has_const | ((uint64) ((const EquivalenceClass *) p)->ec_has_volatile << 1), SIFT_U64_PTR(((const EquivalenceClass *) p)->ec_opfamilies), ((const EquivalenceClass *) p)->ec_collation, SIFT_U64_PTR(((const EquivalenceClass *) p)->ec_members)) : b == 1 ? SIFT_U64_PTR(((const EquivalenceClass *) p)->ec_relids) : b == 2 ? o4(out, SIFT_U64_PTR(((const EquivalenceMember *) p)->em_expr), ((const EquivalenceMember *) p)->em_datatype, ((const EquivalenceMember *) p)->em_is_child, SIFT_U64_PTR(((const EquivalenceMember *) p)->em_relids)) : o4(out, (uint64) ((const PathKey *) p)->pk_opfamily | ((uint64) ((const PathKey *) p)->pk_nulls_first << 32), ((const PathKey *) p)->pk_eclass->ec_collation, SIFT_U64_PTR(((const PathKey *) p)->pk_eclass->ec_members), SIFT_U64_PTR(((const PathKey *) p)->pk_eclass));
		case 47:
		case 48:
		case 51: return pl_get_planner_path(op, p, b, out);
		case 49: return o3(out, ((const AppendRelInfo *) p)->parent_relid, ((const AppendRelInfo *) p)->child_relid, SIFT_U64_PTR(((const AppendRelInfo *) p)->translated_vars));
		case 50: return b == 0 ? o4(out, (uint64) ((const IndexOptInfo *) p)->indexoid | ((uint64) ((const IndexOptInfo *) p)->relam << 32), (uint64) (uint16) ((const IndexOptInfo *) p)->ncolumns | ((uint64) (uint16) ((const IndexOptInfo *) p)->nkeycolumns << 16) | ((uint64) ((const IndexOptInfo *) p)->predOK << 32) | ((uint64) ((const IndexOptInfo *) p)->unique << 33) | ((uint64) ((const IndexOptInfo *) p)->immediate << 34) | ((uint64) ((const IndexOptInfo *) p)->hypothetical << 35) | ((uint64) ((const IndexOptInfo *) p)->amsearcharray << 36), SIFT_U64_PTR(((const IndexOptInfo *) p)->indexprs), SIFT_U64_PTR(((const IndexOptInfo *) p)->indpred)) : o4(out, SIFT_U64_PTR(((const IndexOptInfo *) p)->indexkeys), SIFT_U64_PTR(((const IndexOptInfo *) p)->opfamily), SIFT_U64_PTR(((const IndexOptInfo *) p)->opcintype), SIFT_U64_PTR(((const IndexOptInfo *) p)->indexcollations));
		case 52: return b == 0 ? o4(out, SIFT_U64_PTR(((const Plan *) p)->lefttree), SIFT_U64_PTR(((const Plan *) p)->righttree), SIFT_U64_PTR(((const Plan *) p)->qual), SIFT_U64_PTR(((const Plan *) p)->extParam)) : b == 1 ? o3(out, ((const Scan *) p)->scanrelid, SIFT_U64_PTR(IsA(p, CustomScan) ? ((const CustomScan *) p)->custom_plans : IsA(p, Append) ? ((const Append *) p)->appendplans : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->mergeplans : NIL), IsA(p, SubqueryScan) ? SIFT_U64_PTR(((const SubqueryScan *) p)->subplan) : 0) : o3(out, SIFT_U64_PTR(((const PlannedStmt *) p)->planTree), SIFT_U64_PTR(((const PlannedStmt *) p)->subplans), SIFT_U64_PTR(((const PlannedStmt *) p)->rtable));
		case 53: return b == 0 ? o4(out, (uint64) RelationGetDescr((const Relation) p)->natts, (RelationGetDescr((const Relation) p)->constr && RelationGetDescr((const Relation) p)->constr->has_generated_stored) ? 1 : 0, SIFT_U64_PTR(((const Relation) p)->rd_options), ((const Relation) p)->rd_options ? (uint64) VARSIZE_ANY(((const Relation) p)->rd_options) : 0) : (uint64) TupleDescAttr(RelationGetDescr((const Relation) p), (int) (b - 1))->atttypid | ((uint64) (uint32) TupleDescAttr(RelationGetDescr((const Relation) p), (int) (b - 1))->atttypmod << 32);
		case 54:
			if (b == 1)
			{
				const SiftStoreOps *ops = p;
				const SiftZoneOps *z = ops->zone;
				const SiftOrderOps *o = ops->order;
				const SiftJsonbOps *j = ops->jsonb;

				return o4(out, z ? ((uint64) z->table_text | ((uint64) z->table_star << 1) | ((uint64) z->table_json << 2) | ((uint64) (uint32) z->batch_cols << 32)) : 0,
						  o ? ((uint64) o->rows_serves | ((uint64) (o->scan_rows != NULL) << 8) | ((uint64) (o->walk_rows != NULL) << 9) | ((uint64) (o->lead_att != NULL) << 10)) : 0,
						  j ? ((uint64) j->exact_values | ((uint64) j->doc_presence << 1) | ((uint64) j->int_casts << 2) | ((uint64) j->unnest_raise_rows << 3) | ((uint64) (j->unnest_par != NULL) << 4)) : 0,
						  (uint64) (ops->par != NULL) | ((uint64) (ops->scope && ops->scope->topk_paths) << 1));
			}
			return b == 0 ? o4(out, SIFT_U64_PTR(((const SiftStoreOps *) p)->zone), SIFT_U64_PTR(((const SiftStoreOps *) p)->order), SIFT_U64_PTR(((const SiftStoreOps *) p)->jsonb), SIFT_U64_PTR(((const SiftStoreOps *) p)->scope)) : b == 2 ? o3(out, (uint64) ((const SiftColSchema *) p)->ncols, ((const SiftColSchema *) p)->connected, SIFT_U64_PTR(((const SiftColSchema *) p)->cols)) : b == 3 ? o2(out, SIFT_U64_PTR(((const SiftColRel *) p)->schema), (uint64) ((const SiftColRel *) p)->natts) : b == 4 ? f64_bits(((const SiftAggAggPrice *) p)->range_prune) : b == 5 ? o3(out, SIFT_U64_PTR(((const SiftAggScopeRoute *) p)->next), SIFT_U64_PTR(((const SiftAggScopeRoute *) p)->keys), ((const SiftAggScopeRoute *) p)->summary_oid) : o3(out, SIFT_U64_PTR(((const SiftAggResolver *) p)->column), SIFT_U64_PTR(((const SiftAggResolver *) p)->ctx), ((const SiftAggResolver *) p)->arith_ok);
		case 55: return b == 0 ? o4(out, f64_bits(cpu_operator_cost), f64_bits(cpu_tuple_cost), (uint64) (int64) work_mem, (uint64) (int64) max_parallel_workers_per_gather) : b == 1 ? o4(out, sift_enable_agg, sift_agg_force, sift_work_budget(), SIFT_U64_PTR(CurrentMemoryContext)) : b == 2 ? o4(out, (uint64) sift_limit(agg_case_conds, SIFT_AGG_MAX_CASE), (uint64) sift_limit(arith_tokens, SIFT_ARITH_MAX_TOKENS), (uint64) sift_limit(arith_stack, SIFT_ARITH_MAX_STACK), (uint64) sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS)) : b == 3 ? o4(out, (uint64) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K), (uint64) sift_limit(agg_lock_k, SIFT_LOCK_MAX_K), (uint64) sift_limit(lateral_union_arms, SIFT_LATERAL_UNION_MAX_ARMS), (uint64) sift_limit(lateral_union_distinct, SIFT_LATERAL_UNION_MAX_DISTINCT)) : b == 4 ? o4(out, SIFT_U64_PTR(&sift_agg_group_path_methods), SIFT_U64_PTR(&sift_agg_plan_methods), SIFT_U64_PTR(&sift_agg_ordered_plan_methods), SIFT_U64_PTR(sift_agg_push_methods())) : b == 5 ? o2(out, GetDatabaseEncoding() == PG_UTF8, pg_database_encoding_max_length()) : o4(out, UPPERREL_GROUP_AGG, UPPERREL_DISTINCT, UPPERREL_ORDERED, UPPERREL_FINAL);
		case 56: return b == 0 ? o4(out, ((const SiftAggRelSource *) p)->reloid, ((const SiftAggRelSource *) p)->is_table, SIFT_U64_PTR(((const SiftAggRelSource *) p)->ix), SIFT_U64_PTR(((const SiftAggRelSource *) p)->part_att)) : SIFT_U64_PTR(&((SiftAggRelSource *) unconstify(void *, p))[b - 1]);
		default: return 0;
	}
}

void
sift_pl_node_get(uint32 op, uint64 a, uint64 b, uint64 *out)
{
	out[0] = pl_node_get_body(op, a, b, out);
}

/* ---- 3. Pure Non-Throwing PG Struct Field Setters ---- */

static uint64
pl_node_set_body(uint32 op, uint64 a, uint64 b, uint64 c, uint64 d)
{
	void	   *p = (void *) (uintptr_t) a;

	switch (op)
	{
		case 1:
			if (b == 5)
			{
				if (c == 1)
					((Query *) p)->hasAggs = d != 0;
				else if (c == 2)
					((Query *) p)->hasSubLinks = d != 0;
#if PG_VERSION_NUM >= 180000
				else if (c == 3)
					((Query *) p)->hasGroupRTE = d != 0;
#endif
				else if (c == 4)
					((Query *) p)->canSetTag = d != 0;
				else if (c == 5)
					((Query *) p)->commandType = (CmdType) d;
				return 0;
			}
			return b == 0 ? V0(((Query *) p)->jointree->quals = (Node *) (uintptr_t) c) : b == 1 ? V0(((Query *) p)->havingQual = (Node *) (uintptr_t) c) : b == 2 ? V0(((Query *) p)->targetList = (List *) (uintptr_t) c) : b == 3 ? V0(((Query *) p)->setOperations = (Node *) (uintptr_t) c) : b == 4 ? V0(((Query *) p)->rtable = (List *) (uintptr_t) c) : b == 6 ? V0(((Query *) p)->jointree->fromlist = (List *) (uintptr_t) c) : b == 7 ? V0(((Query *) p)->groupClause = (List *) (uintptr_t) c) : b == 8 ? V0(((Query *) p)->distinctClause = (List *) (uintptr_t) c) : b == 9 ? V0(((Query *) p)->cteList = (List *) (uintptr_t) c) : b == 10 ? V0(((Query *) p)->jointree = (FromExpr *) (uintptr_t) c) : b == 11 ? V0(((Query *) p)->rteperminfos = (List *) (uintptr_t) c) : b == 12 ? V0((((Query *) p)->queryId = c, ((Query *) p)->stmt_location = (int) (int32) (d & 0xFFFFFFFFU), ((Query *) p)->stmt_len = (int) (int32) (d >> 32))) : b == 13 ? V0(((Query *) p)->querySource = (QuerySource) c) : V0(*(Query *) p = *(const Query *) (uintptr_t) c);
		case 15:
			{
				RangeTblEntry *r = p;

#if PG_VERSION_NUM >= 180000
				if (b == 2)
					return V0(r->groupexprs = (List *) (uintptr_t) c);
#endif
				return b == 0 ? V0(r->rtekind = c == 1 ? RTE_RELATION : c == 2 ? RTE_SUBQUERY : c == 3 ? RTE_JOIN : c == 4 ? RTE_FUNCTION : c == 5 ? RTE_VALUES : c == 6 ? RTE_CTE : RTE_RESULT) : b == 1 ? V0(r->subquery = (Query *) (uintptr_t) c) : b == 3 ? V0(r->ctename = (char *) (uintptr_t) c) : b == 4 ? V0((r->ctelevelsup = (Index) c, r->self_reference = d != 0)) : b == 5 ? V0((r->lateral = c != 0, r->inFromCl = d != 0)) : b == 6 ? V0(r->jointype = c == 0 ? JOIN_INNER : c == 1 ? JOIN_LEFT : c == 2 ? JOIN_FULL : JOIN_RIGHT) : b == 7 ? V0(r->alias = (Alias *) (uintptr_t) c) : b == 8 ? V0(r->eref = (Alias *) (uintptr_t) c) : b == 9 ? (d == 0 ? V0(r->eref->colnames = (List *) (uintptr_t) c) : r->alias ? V0(r->alias->colnames = (List *) (uintptr_t) c) : 0) : b == 10 ? V0((r->coltypes = (List *) (uintptr_t) c, r->coltypmods = (List *) (uintptr_t) d)) : b == 11 ? V0((r->colcollations = (List *) (uintptr_t) c, r->values_lists = (List *) (uintptr_t) d)) : b == 12 ? V0((r->joinaliasvars = (List *) (uintptr_t) c, d != UINT64_MAX ? (r->joinrightcols = (List *) (uintptr_t) d) : NULL)) : b == 13 ? V0((r->joinleftcols = (List *) (uintptr_t) c, r->join_using_alias = (Alias *) (uintptr_t) d)) : V0((r->functions = (List *) (uintptr_t) c, r->perminfoindex = (Index) d));
			}
		case 16: return b == 0 ? V0(((SubLink *) p)->subLinkType = c == 0 ? EXISTS_SUBLINK : c == 1 ? ALL_SUBLINK : c == 2 ? ANY_SUBLINK : c == 3 ? EXPR_SUBLINK : ARRAY_SUBLINK) : b == 1 ? V0((((SubLink *) p)->subselect = (Node *) (uintptr_t) c, ((SubLink *) p)->testexpr = (Node *) (uintptr_t) d)) : b == 2 ? V0(((SubLink *) p)->location = (int) (int64) c) : V0(((SubLink *) p)->operName = (List *) (uintptr_t) c);
		case 17: return b == 0 ? V0(((CommonTableExpr *) p)->ctequery = (Node *) (uintptr_t) c) : b == 1 ? V0(((CommonTableExpr *) p)->cterefcount = (int32) (int64) c) : b == 2 ? V0((((CommonTableExpr *) p)->ctename = (char *) (uintptr_t) c, ((CommonTableExpr *) p)->location = (int) (int64) d)) : V0(((CommonTableExpr *) p)->ctematerialized = c == 1 ? CTEMaterializeAlways : c == 2 ? CTEMaterializeNever : CTEMaterializeDefault);
		case 18: return b == 0 ? V0(((Aggref *) p)->aggfilter = (Expr *) (uintptr_t) c) : b == 1 ? V0(((Aggref *) p)->args = (List *) (uintptr_t) c) : b == 2 ? V0((((Aggref *) p)->aggno = (int) (int64) c, ((Aggref *) p)->aggtransno = (int) (int64) d)) : b == 3 ? V0((((Aggref *) p)->aggfnoid = (Oid) c, ((Aggref *) p)->aggtype = (Oid) d)) : b == 4 ? V0((((Aggref *) p)->aggargtypes = (List *) (uintptr_t) c, ((Aggref *) p)->aggdistinct = (List *) (uintptr_t) d)) : b == 5 ? V0((((Aggref *) p)->aggcollid = (Oid) c, ((Aggref *) p)->inputcollid = (Oid) d)) : b == 6 ? V0(((c != UINT64_MAX ? (((Aggref *) p)->aggtranstype = (Oid) c) : 0), ((Aggref *) p)->aggstar = d != 0)) : b == 7 ? V0((((Aggref *) p)->aggkind = AGGKIND_NORMAL, ((Aggref *) p)->aggsplit = AGGSPLIT_SIMPLE, ((Aggref *) p)->agglevelsup = (Index) c, ((Aggref *) p)->location = (int) (int64) d)) : V0(((Aggref *) p)->aggdirectargs = (List *) (uintptr_t) c);
		case 19: return b == 0 ? V0(((Var *) p)->varnullingrels = (Bitmapset *) (uintptr_t) c) : b == 1 ? V0((((Var *) p)->varno = (Index) c, ((Var *) p)->varattno = (AttrNumber) (int64) d)) : b == 2 ? V0((((Var *) p)->varnosyn = (Index) c, ((Var *) p)->varattnosyn = (AttrNumber) (int64) d)) : b == 3 ? V0((((Var *) p)->varlevelsup = (Index) c, ((Var *) p)->location = (int) (int64) d)) : V0((((Var *) p)->vartype = (Oid) c, ((Var *) p)->vartypmod = (int32) (int64) (d & 0xFFFFFFFFU), ((Var *) p)->varcollid = (Oid) (d >> 32)));
		case 20: return V0((((PlaceHolderVar *) p)->phnullingrels = (Bitmapset *) (uintptr_t) b, c ? (((PlaceHolderVar *) p)->phexpr = (Expr *) (uintptr_t) c) : NULL));
		case 21: return b == 0 ? V0(((FromExpr *) p)->quals = (Node *) (uintptr_t) c) : b == 1 ? V0(((FromExpr *) p)->fromlist = (List *) (uintptr_t) c) : b == 2 ? V0(((JoinExpr *) p)->quals = (Node *) (uintptr_t) c) : b == 3 ? V0((((JoinExpr *) p)->larg = (Node *) (uintptr_t) c, ((JoinExpr *) p)->rarg = (Node *) (uintptr_t) d)) : b == 4 ? V0((((JoinExpr *) p)->jointype = c == 0 ? JOIN_INNER : c == 1 ? JOIN_LEFT : c == 2 ? JOIN_FULL : JOIN_RIGHT, ((JoinExpr *) p)->rtindex = (int) (int64) d)) : V0(((RangeTblRef *) p)->rtindex = (int) (int64) c);
		case 22: return b == 0 ? V0(((TargetEntry *) p)->expr = (Expr *) (uintptr_t) c) : b == 1 ? V0((((TargetEntry *) p)->resno = (AttrNumber) (int64) c, ((TargetEntry *) p)->ressortgroupref = (Index) d)) : b == 2 ? V0(((BooleanTest *) p)->arg = (Expr *) (uintptr_t) c) : b == 3 ? V0((((CaseExpr *) p)->arg = (Expr *) (uintptr_t) c, ((CaseExpr *) p)->defresult = (Expr *) (uintptr_t) d)) : b == 4 ? V0((((CaseWhen *) p)->expr = (Expr *) (uintptr_t) c, ((CaseWhen *) p)->result = (Expr *) (uintptr_t) d)) : b == 5 ? V0((((OpExpr *) p)->args = (List *) (uintptr_t) c, d ? (((OpExpr *) p)->opno = (Oid) d) : 0)) : b == 6 ? V0(((OpExpr *) p)->opfuncid = (Oid) c) : b == 7 ? V0(NodeSetTag(p, T_DistinctExpr)) : b == 8 ? V0(((NullTest *) p)->arg = (Expr *) (uintptr_t) c) : b == 9 ? V0(((ScalarArrayOpExpr *) p)->args = (List *) (uintptr_t) c) : b == 10 ? V0((((SetOperationStmt *) p)->colTypes = (List *) (uintptr_t) c, ((SetOperationStmt *) p)->colTypmods = (List *) (uintptr_t) d)) : b == 11 ? V0(((SetOperationStmt *) p)->colCollations = (List *) (uintptr_t) c) : b == 12 ? V0(((RangeTblFunction *) p)->funcexpr = (Node *) (uintptr_t) c) : b == 13 ? V0((((SortGroupClause *) p)->tleSortGroupRef = (Index) c, ((SortGroupClause *) p)->eqop = (Oid) (d & 0xFFFFFFFFU), ((SortGroupClause *) p)->sortop = (Oid) (d >> 32))) : b == 14 ? V0(((SortGroupClause *) p)->hashable = c != 0) : b == 15 ? V0(((CoalesceExpr *) p)->args = (List *) (uintptr_t) c) : b == 16 ? V0(((BoolExpr *) p)->args = (List *) (uintptr_t) c) : b == 17 ? V0((((RowCompareExpr *) p)->largs = (List *) (uintptr_t) c, ((RowCompareExpr *) p)->rargs = (List *) (uintptr_t) d)) : b == 18 ? V0((((JsonExpr *) p)->formatted_expr = (Node *) (uintptr_t) c, ((JsonExpr *) p)->path_spec = (Node *) (uintptr_t) d)) : b == 19 ? V0((((JsonExpr *) p)->passing_values = (List *) (uintptr_t) c, d ? (((JsonExpr *) p)->on_empty = (JsonBehavior *) (uintptr_t) d) : NULL)) : b == 20 ? V0(((JsonExpr *) p)->on_error = (JsonBehavior *) (uintptr_t) c) : b == 21 ? V0(((JsonBehavior *) p)->expr = (Node *) (uintptr_t) c) : b == 22 ? V0((((CaseExpr *) p)->casetype = (Oid) c, ((CaseExpr *) p)->casecollid = (Oid) (d & 0xFFFFFFFFU), ((CaseExpr *) p)->location = (int) (int32) (d >> 32))) : b == 23 ? V0(((CaseExpr *) p)->args = (List *) (uintptr_t) c) : b == 24 ? V0(((CaseWhen *) p)->location = (int) (int64) c) : b == 25 ? V0((((NullTest *) p)->nulltesttype = c ? IS_NOT_NULL : IS_NULL, ((NullTest *) p)->location = (int) (int64) d)) : b == 26 ? V0((((BooleanTest *) p)->booltesttype = (BoolTestType) c, ((BooleanTest *) p)->location = -1)) : b == 27 ? V0((((CoalesceExpr *) p)->coalescetype = (Oid) c, ((CoalesceExpr *) p)->coalescecollid = (Oid) d, ((CoalesceExpr *) p)->location = -1)) : b == 28 ? V0((((Param *) p)->paramkind = PARAM_SUBLINK, ((Param *) p)->paramid = (int) c, ((Param *) p)->paramtype = (Oid) (d & 0xFFFFFFFFU), ((Param *) p)->paramtypmod = (int32) (d >> 32), ((Param *) p)->location = -1)) : b == 29 ? V0(((Param *) p)->paramcollid = (Oid) c) : V0((((ScalarArrayOpExpr *) p)->opno = (Oid) c, ((ScalarArrayOpExpr *) p)->opfuncid = (Oid) (d & 0xFFFFFFFFU), ((ScalarArrayOpExpr *) p)->inputcollid = (Oid) (d >> 32), ((ScalarArrayOpExpr *) p)->useOr = true, ((ScalarArrayOpExpr *) p)->location = -1));
		case 23: return b == 0 ? V0(((RelOptInfo *) p)->reltarget = (PathTarget *) (uintptr_t) c) : b == 1 ? V0((((RelOptInfo *) p)->pathlist = (List *) (uintptr_t) c, d ? (((RelOptInfo *) p)->cheapest_startup_path = ((RelOptInfo *) p)->cheapest_total_path = NULL) : NULL)) : b == 2 ? V0((((IndexOptInfo *) p)->indpred = (List *) (uintptr_t) c, ((IndexOptInfo *) p)->indexprs = (List *) (uintptr_t) d)) : b == 3 ? V0(((IndexOptInfo *) p)->indexkeys = (int *) (uintptr_t) c) : b == 4 ? V0((((Path *) p)->parent = (RelOptInfo *) (uintptr_t) c, d ? (((Path *) p)->pathtarget = (PathTarget *) (uintptr_t) d) : NULL)) : b == 5 ? V0((((Path *) p)->pathkeys = (List *) (uintptr_t) c, d ? (((Path *) p)->rows = bits_f64(d)) : 0.0)) : b == 6 ? V0((((Path *) p)->startup_cost = bits_f64(c), ((Path *) p)->total_cost = bits_f64(d))) : b == 7 ? V0((((Path *) p)->parallel_aware = (c & 1) != 0, ((Path *) p)->parallel_safe = (c & 2) != 0, ((Path *) p)->parallel_workers = (int) (int64) d)) : b == 8 ? V0(((CustomPath *) p)->custom_private = (List *) (uintptr_t) c) : b == 9 ? V0(((WindowAggPath *) p)->subpath = (Path *) (uintptr_t) c) : b == 10 ? V0(((PlannerInfo *) p)->glob->relationOids = (List *) (uintptr_t) c) : b == 11 ? V0(((PathTarget *) p)->exprs = (List *) (uintptr_t) c) : b == 12 ? V0((((CustomScan *) p)->scan.plan.targetlist = (List *) (uintptr_t) c, ((CustomScan *) p)->scan.plan.qual = (List *) (uintptr_t) d)) : b == 13 ? V0((((CustomScan *) p)->custom_scan_tlist = (List *) (uintptr_t) c, ((CustomScan *) p)->custom_private = (List *) (uintptr_t) d)) : b == 14 ? V0((((CustomScan *) p)->custom_plans = (List *) (uintptr_t) c, ((CustomScan *) p)->methods = (const CustomScanMethods *) (uintptr_t) d)) : b == 15 ? V0((((CustomScan *) p)->scan.scanrelid = 0, ((CustomScan *) p)->flags = (uint32) c, ((CustomScan *) p)->scan.plan.parallel_safe = d != 0)) : b == 16 ? V0(((CustomScan *) p)->custom_exprs = (List *) (uintptr_t) c) : V0((((CustomPath *) p)->path.pathtype = T_CustomScan, ((CustomPath *) p)->methods = (const CustomPathMethods *) (uintptr_t) c, ((CustomPath *) p)->custom_paths = (List *) (uintptr_t) d));
		case 24: return b == 0 ? V0(((SiftAggRelSource *) p)->part_att = (const AttrNumber *) (uintptr_t) c) : V0(((SiftAggRelSource *) p)->ix = (IndexOptInfo *) (uintptr_t) c);
		default: return 0;
	}
}

void
sift_pl_node_set(uint32 op, uint64 a, uint64 b, uint64 c, uint64 d)
{
	(void) pl_node_set_body(op, a, b, c, d);
}

/* ---- 4. SIFT_HOST_TRY-Guarded Throwing PG C-API Leaves ---- */

static bool
pl_con_single(HeapTuple tup, TupleDesc td, AttrNumber col, bool is_oid, uint32 *out)
{
	bool		isnull;
	Datum		d = heap_getattr(tup, col, td, &isnull);
	ArrayType  *arr;

	if (isnull)
		return false;
	arr = DatumGetArrayTypeP(d);
	if (ARR_NDIM(arr) != 1 || ARR_HASNULL(arr) || ARR_DIMS(arr)[0] != 1)
		return false;
	*out = is_oid ? ((Oid *) ARR_DATA_PTR(arr))[0] : (uint32) (uint16) ((int16 *) ARR_DATA_PTR(arr))[0];
	return true;
}

static bool
pl_scan_constraint(bool is_fk, Oid relid, AttrNumber att, Oid confrel, AttrNumber confatt, Oid eqop, Oid *opf, Oid *coll)
{
	Relation	cr = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyData ky;
	SysScanDesc sc;
	HeapTuple	tup;
	bool		found = false;

	ScanKeyInit(&ky, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
	sc = systable_beginscan(cr, ConstraintRelidTypidNameIndexId, true, NULL, 1, &ky);
	while (HeapTupleIsValid(tup = systable_getnext(sc)))
	{
		Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tup);
		uint32		a1, a2, pfeq;

		if (!con->convalidated || con->condeferrable || !pl_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_conkey, false, &a1) || (int16) a1 != att)
			continue;
		if (!is_fk)
		{
			HeapTuple	ixt;

			if ((con->contype != CONSTRAINT_PRIMARY && con->contype != CONSTRAINT_UNIQUE) || !OidIsValid(con->conindid))
				continue;
			ixt = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(con->conindid));
			if (!HeapTupleIsValid(ixt))
				continue;
			{
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(ixt);

				if (ix->indisunique && ix->indimmediate && ix->indisvalid && ix->indislive &&
					(!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(ixt->t_data), TransactionXmin)) &&
					ix->indnkeyatts == 1 && ix->indkey.values[0] == att &&
					heap_attisnull(ixt, Anum_pg_index_indpred, NULL) && heap_attisnull(ixt, Anum_pg_index_indexprs, NULL))
				{
					*opf = get_opclass_family(((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indclass)))->values[0]);
					*coll = ((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indcollation)))->values[0];
					found = OidIsValid(*opf);
				}
			}
			ReleaseSysCache(ixt);
		}
		else if (con->contype == CONSTRAINT_FOREIGN && con->confrelid == confrel &&
				 pl_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_confkey, false, &a2) && (int16) a2 == confatt &&
				 pl_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_conpfeqop, true, &pfeq) &&
				 (eqop == pfeq || equality_ops_are_compatible(eqop, pfeq)))
			found = true;
		if (found)
			break;
	}
	systable_endscan(sc);
	table_close(cr, AccessShareLock);
	return found;
}

static void *
pl_make_or_copy(uint32 k, const void *src)
{
	static const Size sz[] = {
		0, sizeof(Query), sizeof(RangeTblEntry), sizeof(RangeTblRef), sizeof(FromExpr), sizeof(JoinExpr),
		sizeof(CommonTableExpr), sizeof(SortGroupClause), sizeof(Param), sizeof(NullTest), sizeof(BooleanTest),
		sizeof(CaseExpr), sizeof(CaseWhen), sizeof(CoalesceExpr), sizeof(BoolExpr), sizeof(RowCompareExpr),
		sizeof(JsonExpr), sizeof(JsonBehavior), sizeof(ScalarArrayOpExpr), sizeof(SubLink), sizeof(Aggref),
		sizeof(CustomPath), sizeof(CustomScan), sizeof(WindowAggPath), sizeof(SubqueryScanPath),
		sizeof(IndexOptInfo), sizeof(RelOptInfo), sizeof(AggPath), sizeof(GroupPath), sizeof(GroupingSetsPath),
		sizeof(ProjectionPath), sizeof(PathTarget)
	};
	static const NodeTag tg[] = {
		0, T_Query, T_RangeTblEntry, T_RangeTblRef, T_FromExpr, T_JoinExpr,
		T_CommonTableExpr, T_SortGroupClause, T_Param, T_NullTest, T_BooleanTest,
		T_CaseExpr, T_CaseWhen, T_CoalesceExpr, T_BoolExpr, T_RowCompareExpr,
		T_JsonExpr, T_JsonBehavior, T_ScalarArrayOpExpr, T_SubLink, T_Aggref,
		T_CustomPath, T_CustomScan, T_WindowAggPath, T_SubqueryScanPath,
		T_IndexOptInfo, T_RelOptInfo, T_AggPath, T_GroupPath, T_GroupingSetsPath,
		T_ProjectionPath, T_PathTarget
	};
	void	   *dst;

	if (k == 0 || k >= lengthof(sz))
		return src ? copyObjectImpl(src) : NULL;
	if (src != NULL)
		return memcpy(palloc(sz[k]), src, sz[k]);
	dst = palloc0(sz[k]);
	((Node *) dst)->type = tg[k];
	return dst;
}

static uint64
pl_pg_try_cat(uint32 op, const uint64 *a, uint64 *out)
{
	if (op == 59)
	{
		Oid			sop = InvalidOid, eqop = InvalidOid;
		bool		h = false;

		get_sort_group_operators((Oid) a[0], a[1] != 0, a[2] != 0, false, &sop, &eqop, NULL, &h);
		return o3(out, sop, eqop, h);
	}
	if (op == 75)
	{
		bool		d = false;
		Oid			eq = get_equality_op_for_ordering_op((Oid) a[0], &d);

		return o2(out, eq, d);
	}
	if (op == 77)
	{
		Oid			t = (Oid) a[1];

		return LookupFuncName(list_make2(makeString("pg_catalog"), makeString(P(0))), 1, &t, false);
	}
	if (op == 80)
	{
		Oid			tp = 0, cl = 0;
		int32		tm = -1;

		get_atttypetypmodcoll((Oid) a[0], (AttrNumber) (int64) a[1], &tp, &tm, &cl);
		return o3(out, tp, (uint64) (int64) tm, cl);
	}
	if (op == 81)
	{
		int16		l = 0;
		bool		bv = false;
		char		al = 'i';

		get_typlenbyvalalign((Oid) a[0], &l, &bv, &al);
		return o4(out, (uint64) (int64) l, bv, (uint64) (uint8) al, (uint64) (int64) get_typavgwidth((Oid) a[0], -1));
	}
	if (op == 83)
	{
		TypeCacheEntry *tc = lookup_type_cache((Oid) a[0], (int) a[1]);

		return a[2] == 1 ? o4(out, tc->eq_opr, tc->lt_opr, tc->gt_opr, tc->btree_opf) : o3(out, tc->hash_proc, SIFT_U64_PTR(tc), tc->rng_collation);
	}
	if (op == 84)
	{
		HeapTuple	tp = SearchSysCache1(a[0] == 0 ? AGGFNOID : PROCOID, ObjectIdGetDatum((Oid) a[1]));
		uint64		r;

		if (!HeapTupleIsValid(tp))
			return 0;
		if (a[0] == 0)
			r = o2(out, 1, ((Form_pg_aggregate) GETSTRUCT(tp))->aggtranstype);
		else
			r = o4(out, 1, ((Form_pg_proc) GETSTRUCT(tp))->provolatile == PROVOLATILE_IMMUTABLE, ((Form_pg_proc) GETSTRUCT(tp))->proleakproof, ((Form_pg_proc) GETSTRUCT(tp))->pronamespace);
		ReleaseSysCache(tp);
		return r;
	}
	if (op == 85)
	{
		Oid			opf = (Oid) a[6], coll = (Oid) a[7];
		bool		ok = pl_scan_constraint(a[0] != 0, (Oid) a[1], (AttrNumber) (int64) a[2], (Oid) a[3], (AttrNumber) (int64) a[4], (Oid) a[5], &opf, &coll);

		return o3(out, ok, opf, coll);
	}
	if (op == 88)
	{
		int			dims = (int) a[2], lbs = 1;

		return SIFT_U64_PTR(a[6] ? construct_md_array(P(0), P(1), 1, &dims, &lbs, (Oid) a[3], (int) (int64) a[4], (a[5] & 1) != 0, (char) (a[5] >> 8)) : construct_array(P(0), dims, (Oid) a[3], (int) (int64) a[4], (a[5] & 1) != 0, (char) (a[5] >> 8)));
	}
	if (op == 89)
	{
		RangeBound	lo = {(Datum) a[1], (a[3] & 1) != 0, (a[3] & 2) != 0, true};
		RangeBound	hi = {(Datum) a[2], (a[3] & 4) != 0, (a[3] & 8) != 0, false};

		return (uint64) RangeTypePGetDatum(range_serialize(P(0), &lo, &hi, (a[3] & 16) != 0, NULL));
	}
	if (op == 91)
	{
		text	   *t = DatumGetTextPP((Datum) a[0]);

		return o2(out, SIFT_U64_PTR(VARDATA_ANY(t)), (uint64) VARSIZE_ANY_EXHDR(t));
	}
	if (op == 99 || op == 100)
	{
		AggClauseCosts cc = {0};

		get_agg_clause_costs(P(0), AGGSPLIT_SIMPLE, &cc);
		return op == 99 ? SIFT_U64_PTR(create_agg_path(P(0), P(1), P(2), P(3), (AggStrategy) a[4], AGGSPLIT_SIMPLE, P(5), P(6), &cc, bits_f64(a[7]))) : SIFT_U64_PTR(create_groupingsets_path(P(0), P(1), P(2), P(3), (AggStrategy) a[4], P(5), &cc));
	}
	if (op == 108)
	{
		int			pre = 0;
		bool		ok = pathkeys_count_contained_in(P(0), P(1), &pre);

		return o2(out, ok, (uint64) (int64) pre);
	}
	if (op == 112)
	{
		QualCost	qc = {0};

		cost_qual_eval_node(&qc, P(0), P(1));
		return o2(out, f64_bits(qc.startup), f64_bits(qc.per_tuple));
	}
	if (op == 114)
	{
		Cost		rnd = 0;

		get_tablespace_page_costs((Oid) a[0], &rnd, NULL);
		return f64_bits(rnd);
	}
	if (op == 125)
	{
		Path		tmp = {0};

		sift_cost_internal_sort(&tmp, P(0), bits_f64(a[1]), bits_f64(a[2]), (int) a[3], bits_f64(a[4]), (int) a[5], bits_f64(a[6]));
		return o2(out, f64_bits(tmp.startup_cost), f64_bits(tmp.total_cost));
	}
	return 0;
}

static uint64
pl_pg_try_body(uint32 op, const uint64 *a, uint64 *out)
{
	switch (op)
	{
		case 1: return (sift_pt_list_dispatch(a[0], a[1], a[2], (int) a[3], out), out[0]);
		case 2: return a[3] == 0 ? SIFT_U64_PTR(lcons(P(0), P(1))) : a[3] == 1 ? SIFT_U64_PTR(lappend_int(P(0), (int) (int64) a[1])) : a[3] == 2 ? SIFT_U64_PTR(lappend_oid(P(0), (Oid) a[1])) : a[3] == 3 ? SIFT_U64_PTR(list_make1_oid((Oid) a[0])) : a[3] == 4 ? SIFT_U64_PTR(list_make1_int((int) (int64) a[0])) : a[3] == 5 ? SIFT_U64_PTR(list_concat_copy(P(0), P(1))) : a[3] == 6 ? SIFT_U64_PTR(list_copy_head(P(0), (int) a[1])) : a[3] == 7 ? SIFT_U64_PTR(list_delete_first(P(0))) : a[3] == 8 ? SIFT_U64_PTR(list_delete_last(P(0))) : a[3] == 9 ? SIFT_U64_PTR(list_delete_ptr(P(0), P(1))) : a[3] == 10 ? SIFT_U64_PTR(list_insert_nth(P(0), (int) a[1], P(2))) : a[3] == 11 ? SIFT_U64_PTR(list_difference_ptr(P(0), P(1))) : a[3] == 12 ? (uint64) list_member_oid(P(0), (Oid) a[1]) : a[3] == 13 ? SIFT_U64_PTR(list_append_unique_oid(P(0), (Oid) a[1])) : a[3] == 14 ? V0(list_free_deep(P(0))) : V0(list_sort(P(0), pl_total_cost_order));
		case 18: return a[2] == 0 ? bms_is_empty(P(0)) : a[2] == 1 ? (uint64) bms_membership(P(0)) : a[2] == 2 ? (uint64) bms_singleton_member(P(0)) : a[2] == 3 ? bms_is_member((int) (int64) a[1], P(0)) : a[2] == 4 ? bms_equal(P(0), P(1)) : a[2] == 5 ? bms_is_subset(P(0), P(1)) : a[2] == 6 ? (uint64) (int64) bms_next_member(P(0), (int) (int64) a[1]) : a[2] == 7 ? SIFT_U64_PTR(bms_make_singleton((int) (int64) a[0])) : a[2] == 8 ? SIFT_U64_PTR(bms_copy(P(0))) : a[2] == 9 ? SIFT_U64_PTR(bms_union(P(0), P(1))) : a[2] == 10 ? SIFT_U64_PTR(bms_add_member(P(0), (int) (int64) a[1])) : V0(bms_free(P(0)));
		case 19: return a[0] == 0 ? SIFT_U64_PTR(palloc(a[1])) : a[0] == 1 ? SIFT_U64_PTR(palloc0(a[1])) : a[0] == 2 ? V0(pfree(P(1))) : a[0] == 3 ? SIFT_U64_PTR(pstrdup(P(1))) : SIFT_U64_PTR(repalloc(P(1), a[2]));
		case 20: return a[0] == 0 ? SIFT_U64_PTR(MemoryContextSwitchTo(P(1))) : a[0] == 1 ? V0(MemoryContextReset(P(1))) : a[0] == 2 ? V0(MemoryContextDelete(P(1))) : SIFT_U64_PTR(sift_mem_allocset_create(P(1), P(2)));
		case 21: return SIFT_U64_PTR(pl_make_or_copy((uint32) a[0], P(1)));
		case 22: return SIFT_U64_PTR(makeVar((Index) a[0], (AttrNumber) (int64) a[1], (Oid) a[2], (int32) (int64) a[3], (Oid) a[4], (Index) a[5]));
		case 24: return SIFT_U64_PTR(makeConst((Oid) a[0], (int32) (int64) a[1], (Oid) a[2], (int) (int64) a[3], (Datum) a[4], a[5] != 0, a[6] != 0));
		case 27: return SIFT_U64_PTR(make_opclause((Oid) a[0], (Oid) a[1], false, P(2), P(3), InvalidOid, (Oid) a[4]));
		case 28: return a[4] == 0 ? SIFT_U64_PTR(makeFuncExpr((Oid) a[0], (Oid) a[1], P(2), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL)) : a[4] == 1 ? SIFT_U64_PTR(makeBoolExpr(a[0] == 0 ? AND_EXPR : a[0] == 1 ? OR_EXPR : NOT_EXPR, P(1), -1)) : a[4] == 2 ? SIFT_U64_PTR(makeTargetEntry(P(0), (AttrNumber) (int64) a[1], P(2), a[3] != 0)) : a[4] == 3 ? SIFT_U64_PTR(makeBoolConst(a[0] != 0, a[1] != 0)) : a[4] == 4 ? SIFT_U64_PTR(makeNullConst((Oid) a[0], (int32) (int64) a[1], (Oid) a[2])) : a[4] == 5 ? SIFT_U64_PTR(makeVarFromTargetEntry((Index) a[0], P(1))) : a[4] == 6 ? SIFT_U64_PTR(makeAlias(P(0), P(1))) : a[4] == 7 ? SIFT_U64_PTR(makeFromExpr(P(0), P(1))) : SIFT_U64_PTR(makeString(P(0)));
		case 34: return a[2] == 0 ? SIFT_U64_PTR(make_andclause(P(0))) : a[2] == 1 ? SIFT_U64_PTR(make_orclause(P(0))) : a[2] == 2 ? SIFT_U64_PTR(make_notclause(P(0))) : a[2] == 3 ? SIFT_U64_PTR(make_and_qual(P(0), P(1))) : a[2] == 4 ? SIFT_U64_PTR(make_ands_implicit(P(0))) : a[2] == 5 ? SIFT_U64_PTR(make_ands_explicit(P(0))) : (is_notclause(P(0)) ? o2(out, 1, SIFT_U64_PTR(get_notclausearg(P(0)))) : 0);
		case 41: return a[2] == 0 ? (uint64) equal(P(0), P(1)) : a[2] == 1 ? SIFT_U64_PTR(copyObject(P(0))) : a[2] == 2 ? SIFT_U64_PTR(negate_clause(P(0))) : a[2] == 3 ? SIFT_U64_PTR(eval_const_expressions(P(0), P(1))) : a[2] == 4 ? V0(fix_opfuncids(P(0))) : SIFT_U64_PTR(sift_strip_relabel(P(0)));
		case 43: return SIFT_U64_PTR(coerce_to_target_type(NULL, P(0), (Oid) a[1], (Oid) a[2], (int32) (int64) a[3], a[4] != 0 ? COERCION_EXPLICIT : COERCION_IMPLICIT, COERCE_IMPLICIT_CAST, -1));
		case 47: return a[4] == 0 ? V0(IncrementVarSublevelsUp(P(0), (int) (int64) a[1], (int) (int64) a[2])) : V0(ChangeVarNodes(P(0), (Index) a[1], (Index) a[2], (int) (int64) a[3]));
		case 49:
			{
				List	   *kids = NIL;
				int			fl = (int) a[2];

				if (a[1] == 0)
					expression_tree_walker(P(0), pl_collect_child, &kids);
				else if (a[1] == 1)
					expression_tree_mutator(P(0), pl_collect_mut_child, &kids);
				else if (a[1] == 2)
					query_tree_walker(P(0), pl_collect_child, &kids, fl);
				else if (a[1] == 3)
					query_tree_mutator(P(0), pl_collect_mut_child, &kids, fl & ~QTW_DONT_COPY_QUERY);
				else
					range_table_entry_walker(P(0), pl_collect_child, &kids, fl);
				return SIFT_U64_PTR(kids);
			}
		case 50:
			{
				PlReplCx	cx = {P(1), 0, (int) a[2]};

				return a[3] == 0 ? SIFT_U64_PTR(expression_tree_mutator(P(0), pl_replace_child, &cx)) : SIFT_U64_PTR(query_tree_mutator(P(0), pl_replace_child, &cx, (int) a[4]));
			}
		case 51: return a[3] == 0 ? SIFT_U64_PTR(pull_var_clause(P(0), (int) a[1])) : a[3] == 1 ? SIFT_U64_PTR(a[2] == UINT64_MAX ? pull_varnos(P(0), P(1)) : pull_varnos_of_level(P(0), P(1), (int) a[2])) : a[3] == 2 ? SIFT_U64_PTR(find_nonnullable_vars(P(0))) : SIFT_U64_PTR(get_relids_in_jointree(P(0), false, false));
		case 55: return a[1] == 0 ? contain_volatile_functions(P(0)) : a[1] == 1 ? contain_mutable_functions(P(0)) : a[1] == 2 ? contain_vars_of_level(P(0), (int) a[2]) : a[1] == 3 ? contain_aggs_of_level(P(0), (int) a[2]) : a[1] == 4 ? contain_window_function(P(0)) : a[1] == 5 ? checkExprHasSubLink(P(0)) : a[1] == 6 ? expression_returns_set(P(0)) : a[1] == 7 ? contain_leaked_vars(P(0)) : a[1] == 8 ? contain_subplans(P(0)) : a[1] == 9 ? contain_var_clause(P(0)) : sift_const_list(P(0));
		case 57: return a[3] == 0 ? SIFT_U64_PTR(get_sortgroupclause_expr(P(0), P(1))) : a[3] == 1 ? SIFT_U64_PTR(get_sortgrouplist_exprs(P(0), P(1))) : a[3] == 2 ? (uint64) assignSortGroupRef(P(0), P(1)) : a[3] == 3 ? SIFT_U64_PTR(get_tle_by_resno(P(0), (AttrNumber) (int64) a[1])) : a[3] == 4 ? SIFT_U64_PTR(tlist_member(P(0), P(1))) : a[3] == 5 ? (uint64) count_nonjunk_tlist_entries(P(0)) : a[3] == 6 ? SIFT_U64_PTR(expand_grouping_sets(P(0), a[1] != 0, (int) (int64) a[2])) : a[3] == 7 ? SIFT_U64_PTR(deparse_expression(P(0), deparse_context_for(get_rel_name((Oid) a[1]), (Oid) a[1]), true, false)) : a[3] == 8 ? SIFT_U64_PTR(getRTEPermissionInfo(P(0), P(1))) : SIFT_U64_PTR(get_sortgroupref_clause_noerr((Index) a[0], P(1)));
		case 68: return o3(out, exprType(P(0)), (uint64) (int64) exprTypmod(P(0)), exprCollation(P(0)));
		case 69: return a[0] ? o3(out, SIFT_U64_PTR(get_func_name((Oid) a[0])), get_func_namespace((Oid) a[0]), get_func_rettype((Oid) a[0])) : o3(out, 0, 0, 0);
		case 70: return a[0] ? o4(out, get_opcode((Oid) a[0]), op_strict((Oid) a[0]), get_commutator((Oid) a[0]), get_negator((Oid) a[0])) : o4(out, 0, 0, 0, 0);
		case 71: return o4(out, a[0] ? SIFT_U64_PTR(get_opname((Oid) a[0])) : 0, a[0] ? get_oprrest((Oid) a[0]) : 0, a[1] ? func_strict((Oid) a[1]) : 0, a[2] ? get_opclass_family((Oid) a[2]) : 0);
		case 72: return o4(out, a[0] && a[1] ? (uint64) get_op_opfamily_strategy((Oid) a[0], (Oid) a[1]) : 0, a[0] && a[1] ? op_in_opfamily((Oid) a[0], (Oid) a[1]) : 0, a[0] && a[2] ? op_mergejoinable((Oid) a[0], (Oid) a[2]) : 0, a[0] && a[2] ? op_hashjoinable((Oid) a[0], (Oid) a[2]) : 0);
		case 73: return a[4] == 0 ? (uint64) get_opfamily_member((Oid) a[0], (Oid) a[1], (Oid) a[2], (int16) (int64) a[3]) : a[4] == 1 ? (uint64) equality_ops_are_compatible((Oid) a[0], (Oid) a[1]) : a[4] == 2 ? (uint64) IsBinaryCoercible((Oid) a[0], (Oid) a[1]) : (uint64) OpernameGetOprid(a[0] ? list_make2(makeString("pg_catalog"), makeString(P(1))) : list_make1(makeString(P(1))), (Oid) a[2], (Oid) a[3]);
		case 78: return a[4] == 0 ? (a[0] ? o4(out, getBaseType((Oid) a[0]), get_element_type((Oid) a[0]), get_array_type((Oid) a[0]), type_is_rowtype((Oid) a[0])) : o4(out, 0, 0, 0, 0)) : a[4] == 1 ? o4(out, a[0] && a[1] ? get_atttype((Oid) a[0], (AttrNumber) (int64) a[1]) : 0, a[2] ? type_is_collatable((Oid) a[2]) : 0, a[3] ? get_collation_isdeterministic((Oid) a[3]) : 0, a[0] ? has_subclass((Oid) a[0]) : 0) : a[4] == 3 ? (a[0] ? (uint64) get_array_type((Oid) a[0]) : 0) : (a[0] ? o2(out, SIFT_U64_PTR(get_rel_name((Oid) a[0])), (uint64) (uint8) get_rel_relkind((Oid) a[0])) : o2(out, 0, 0));
		case 86: return a[0] == 0 ? (uint64) OidFunctionCall1Coll((Oid) a[1], (Oid) a[2], (Datum) a[3]) : a[0] == 1 ? DatumGetBool(OidFunctionCall2Coll((Oid) a[1], (Oid) a[2], (Datum) a[3], (Datum) a[4])) : (uint64) (int64) DatumGetInt32(FunctionCall2Coll(&((TypeCacheEntry *) P(1))->rng_cmp_proc_finfo, ((TypeCacheEntry *) P(1))->rng_collation, (Datum) a[2], (Datum) a[3]));
		case 87: return a[0] == 0 ? datumIsEqual((Datum) a[1], (Datum) a[2], a[3] != 0, (int) (int64) a[4]) : a[0] == 1 ? datum_image_hash((Datum) a[1], a[2] != 0, (int) (int64) a[3]) : a[0] == 2 ? datum_image_eq((Datum) a[1], (Datum) a[2], a[3] != 0, (int) (int64) a[4]) : a[0] == 3 ? (uint64) RangeIsEmpty(DatumGetRangeTypeP((Datum) a[1])) : SIFT_U64_PTR(cstring_to_text_with_len(P(1), (int) a[2]));
		case 93:
			{
				Datum		d = (Datum) a[0];
				int16		tl = (int16) (int64) a[2];

				if (a[1])
					return hash_bytes((const unsigned char *) &d, sizeof(Datum));
				if (tl == -1)
				{
					struct varlena *v = PG_DETOAST_DATUM_PACKED(d);
					uint32		h = hash_bytes((const unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v));

					if ((Pointer) v != DatumGetPointer(d))
						pfree(v);
					return h;
				}
				return tl == -2 ? hash_bytes((const unsigned char *) DatumGetCString(d), strlen(DatumGetCString(d))) : hash_bytes((const unsigned char *) DatumGetPointer(d), tl);
			}
		case 94: return a[0] == 0 ? SIFT_U64_PTR(index_open((Oid) a[1], AccessShareLock)) : a[0] == 1 ? V0(index_close(P(1), NoLock)) : a[0] == 2 ? V0(ExplainPropertyText(P(1), P(2), P(3))) : a[0] == 3 ? V0(ExplainPropertyInteger(P(1), NULL, (int64) a[2], P(3))) : V0(ExplainPropertyList(P(1), P(2), P(3)));
		case 96:
			CHECK_FOR_INTERRUPTS();
			check_stack_depth();
			return 0;
		case 97: return a[6] == 0 ? SIFT_U64_PTR(create_sort_path(P(0), P(1), P(2), P(3), bits_f64(a[4]))) : a[6] == 1 ? SIFT_U64_PTR(create_incremental_sort_path(P(0), P(1), P(2), P(3), (int) a[4], bits_f64(a[5]))) : a[6] == 2 ? SIFT_U64_PTR(create_projection_path(P(0), P(1), P(2), P(3))) : SIFT_U64_PTR(create_subqueryscan_path(P(0), P(1), P(2), a[3] != 0, P(4), P(5)));
		case 103: return a[3] == 0 ? V0(add_path(P(0), P(1))) : a[3] == 1 ? V0(set_cheapest(P(0))) : a[3] == 2 ? (uint64) (int64) compare_path_costs(P(0), P(1), TOTAL_COST) : a[3] == 3 ? f64_bits(clamp_row_est(bits_f64(a[0]))) : a[3] == 4 ? (uint64) pathkeys_contained_in(P(0), P(1)) : a[3] == 5 ? SIFT_U64_PTR(make_pathkeys_for_sortclauses(P(0), P(1), P(2))) : a[3] == 6 ? SIFT_U64_PTR(copy_pathtarget(P(0))) : a[3] == 7 ? V0(set_pathtarget_cost_width(P(0), P(1))) : a[3] == 8 ? f64_bits(estimate_num_groups(P(0), P(1), bits_f64(a[2]), NULL, NULL)) : (uint64) get_hash_memory_limit();
		case 116: return a[4] == 0 ? SIFT_U64_PTR(find_base_rel(P(0), (int) a[1])) : a[4] == 1 ? SIFT_U64_PTR(find_join_rel(P(0), P(1))) : a[4] == 2 ? SIFT_U64_PTR(fetch_upper_rel(P(0), (UpperRelationKind) a[1], NULL)) : a[4] == 3 ? SIFT_U64_PTR(find_placeholder_info(P(0), P(1))->ph_eval_at) : a[4] == 4 ? SIFT_U64_PTR(add_nulling_relids(P(0), P(1), P(2))) : a[4] == 5 ? SIFT_U64_PTR(adjust_appendrel_attrs_multilevel(P(0), P(1), P(2), P(3))) : a[4] == 6 ? (uint64) predicate_implied_by(P(0), P(1), false) : a[4] == 7 ? SIFT_U64_PTR(extract_actual_clauses(P(0), false)) : SIFT_U64_PTR(planner_rt_fetch((Index) a[0], (PlannerInfo *) P(1)));
		case 124:
			{
				EquivalenceMemberIterator it;
				EquivalenceMember *em;
				List	   *ms = NIL;

				setup_eclass_member_iterator(&it, P(0), bms_make_singleton((int) a[1]));
				while ((em = eclass_member_iterator_next(&it)) != NULL)
					ms = lappend(ms, em);
				return SIFT_U64_PTR(ms);
			}
		case 126: return a[3] == 0 ? (uint64) grouping_is_hashable(P(0)) : a[3] == 1 ? (uint64) sift_path_disabled((const Path *) P(0)) : a[3] == 2 ? V0(sift_path_adjust_disabled((Path *) P(0), (const Path *) P(1), (const Path *) P(2))) : a[3] == 3 ? f64_bits(sift_sort_disabled_cost()) : a[3] == 4 ? (uint64) sift_pathkey_sortop((const PathKey *) P(0), (Oid) a[1]) : a[3] == 5 ? (uint64) sift_index_nulls_not_distinct((const IndexOptInfo *) P(0)) : a[3] == 6 ? SIFT_U64_PTR(sift_phv_outer_nulling((PlannerInfo *) P(0), (const PlaceHolderVar *) P(1))) : a[3] == 7 ? SIFT_U64_PTR(sift_agg_copy_custom_path(P(0))) : a[3] == 9 ? SIFT_U64_PTR(psprintf("%.0f groups need %.0f kB, a hash aggregate gets %zu kB", bits_f64(a[0]), bits_f64(a[1]), get_hash_memory_limit() / 1024)) : a[3] == 10 ? SIFT_U64_PTR(psprintf("%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N", (const char *) P(1))) : SIFT_U64_PTR(psprintf("%s OVER () is not an aggregate the scan computes over its arguments and filter", (const char *) P(1)));
		default: return pl_pg_try_cat(op, a, out);
	}
}

SiftStatus
sift_pl_pg_try(uint32 op, const uint64 *a, int na, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	(void) na;
	SIFT_HOST_TRY(err, st)
	{
		out[0] = pl_pg_try_body(op, a, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- 5. SIFT_HOST_TRY-Guarded Typed-Signature & Special External Calls ---- */

static uint64
pl_try_fn_body(uint32 sig, void *fn, const uint64 *a, uint64 *out)
{
	switch (sig)
	{
		case 0: return ((bool (*) (void *)) fn)(P(0));
		case 1: return ((bool (*) (void *, void *)) fn)(P(0), P(1));
		case 2: return ((bool (*) (void *, void *, bool)) fn)(P(0), P(1), a[2] != 0);
		case 3: return ((bool (*) (void *, void *, void *)) fn)(P(0), P(1), P(2));
		case 4: return ((bool (*) (void *, void *, bool, void *)) fn)(P(0), P(1), a[2] != 0, P(3));
		case 5: return ((bool (*) (uint32)) fn)((uint32) a[0]);
		case 6: return ((bool (*) (uint32, uint32)) fn)((uint32) a[0], (uint32) a[1]);
		case 7: return ((bool (*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0);
		case 8: return ((bool (*) (uint32, int)) fn)((uint32) a[0], (int) a[1]);
		case 9: return ((bool (*) (void *, uint32)) fn)(P(0), (uint32) a[1]);
		case 10: return ((bool (*) (void *, double)) fn)(P(0), bits_f64(a[1]));
		case 11: return ((bool (*) (void *, void *, double)) fn)(P(0), P(1), bits_f64(a[2]));
		case 12: return ((bool (*) (void *, bool)) fn)(P(0), a[1] != 0);
		case 13: return ((bool (*) (uint32, uint32, bool)) fn)((uint32) a[0], (uint32) a[1], a[2] != 0);
		case 14: return ((bool (*) (void *, void *, void *, void *, bool)) fn)(P(0), P(1), P(2), P(3), a[4] != 0);
		case 15: return ((bool (*) (void *, uint32, void *)) fn)(P(0), (uint32) a[1], P(2));
		case 16: return ((bool (*) (uint32, uint32, void *, void *, void *)) fn)((uint32) a[0], (uint32) a[1], P(2), P(3), P(4));
		case 17: return ((bool (*) (uint32, bool, void *, int)) fn)((uint32) a[0], a[1] != 0, P(2), (int) a[3]);
		case 18: return ((bool (*) (void *, void *, void *, void *, void *, void *)) fn)(P(0), P(1), P(2), P(3), P(4), P(5));
		case 19: return ((bool (*) (void *, uint32, uint32, void *)) fn)(P(0), (uint32) a[1], (uint32) a[2], P(3));
		case 20: return ((bool (*) (uint32, int, void *, bool)) fn)((uint32) a[0], (int) a[1], P(2), a[3] != 0);
		case 21: return SIFT_U64_PTR(((void *(*) (void *)) fn)(P(0)));
		case 22: return SIFT_U64_PTR(((void *(*) (void *, void *)) fn)(P(0), P(1)));
		case 23: return SIFT_U64_PTR(((void *(*) (void *, bool)) fn)(P(0), a[1] != 0));
		case 24: return SIFT_U64_PTR(((void *(*) (void *, void *, bool)) fn)(P(0), P(1), a[2] != 0));
		case 25: return SIFT_U64_PTR(((void *(*) (void *, void *, void *)) fn)(P(0), P(1), P(2)));
		case 26: return SIFT_U64_PTR(((void *(*) (void *, int)) fn)(P(0), (int) a[1]));
		case 27: return SIFT_U64_PTR(((void *(*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0));
		case 28: return SIFT_U64_PTR(((void *(*) (void *, int32, bool)) fn)(P(0), (int32) a[1], a[2] != 0));
		case 29: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *)) fn)(P(0), P(1), P(2), P(3)));
		case 30: return SIFT_U64_PTR(((void *(*) (void *, uint32, bool, void *, void *)) fn)(P(0), (uint32) a[1], a[2] != 0, P(3), P(4)));
		case 31: return V0(((void (*) (void *)) fn)(P(0)));
		case 32: return V0(((void (*) (void *, void *)) fn)(P(0), P(1)));
		case 33: return V0(((void (*) (void *, void *, void *)) fn)(P(0), P(1), P(2)));
		case 34: return V0(((void (*) (void *, void *, void *, void *)) fn)(P(0), P(1), P(2), P(3)));
		case 35: return V0(((void (*) (void *, void *, void *, void *, void *)) fn)(P(0), P(1), P(2), P(3), P(4)));
		case 36: return V0(((void (*) (void *, void *, void *, void *, void *, void *)) fn)(P(0), P(1), P(2), P(3), P(4), P(5)));
		case 37: return V0(((void (*) (void *, uint32, void *, void *)) fn)(P(0), (uint32) a[1], P(2), P(3)));
		case 38: return V0(((void (*) (void *, void *, void *, uint32, void *)) fn)(P(0), P(1), P(2), (uint32) a[3], P(4)));
		case 39: return V0(((void (*) (void *, double, void *, void *)) fn)(P(0), bits_f64(a[1]), P(2), P(3)));
		case 40: return V0(((void (*) (void *, uint32)) fn)(P(0), (uint32) a[1]));
		case 41: return f64_bits(((double (*) (void *)) fn)(P(0)));
		case 42: return f64_bits(((double (*) (void *, void *)) fn)(P(0), P(1)));
		case 43: return f64_bits(((double (*) (void *, double)) fn)(P(0), bits_f64(a[1])));
		case 44: return f64_bits(((double (*) (void *, void *, double)) fn)(P(0), P(1), bits_f64(a[2])));
		case 45: return f64_bits(((double (*) (void *, void *, int)) fn)(P(0), P(1), (int) a[2]));
		case 46: return f64_bits(((double (*) (void *, void *, int16)) fn)(P(0), P(1), (int16) (int64) a[2]));
		case 47: return f64_bits(((double (*) (void *, void *, double, bool)) fn)(P(0), P(1), bits_f64(a[2]), a[3] != 0));
		case 48: return f64_bits(((double (*) (void *, void *, double, void *)) fn)(P(0), P(1), bits_f64(a[2]), P(3)));
		case 49: return f64_bits(((double (*) (void *, double, double, void *)) fn)(P(0), bits_f64(a[1]), bits_f64(a[2]), P(3)));
		case 50: return f64_bits(((double (*) (double)) fn)(bits_f64(a[0])));
		case 51: return f64_bits(((double (*) (bool)) fn)(a[0] != 0));
		case 52: return f64_bits(((double (*) (uint32)) fn)((uint32) a[0]));
		case 53: return f64_bits(((double (*) (double, double, double)) fn)(bits_f64(a[0]), bits_f64(a[1]), bits_f64(a[2])));
		case 54: return f64_bits(((double (*) (void *, uint32, void *)) fn)(P(0), (uint32) a[1], P(2)));
		case 55: return f64_bits(((double (*) (void *, void *, void *, uint32, bool)) fn)(P(0), P(1), P(2), (uint32) a[3], a[4] != 0));
		case 56: return (uint64) (int64) ((int (*) (void *)) fn)(P(0));
		case 57: return (uint64) (int64) ((int (*) (void *, int)) fn)(P(0), (int) a[1]);
		case 58: return (uint64) (int64) ((int (*) (void *, void *)) fn)(P(0), P(1));
		case 59: return (uint64) (int64) ((int (*) (uint32, uint32)) fn)((uint32) a[0], (uint32) a[1]);
		case 60: return ((uint32 (*) (uint32)) fn)((uint32) a[0]);
		case 61: return ((uint32 (*) (void *, int)) fn)(P(0), (int) a[1]);
		case 62: return ((uint64 (*) (void *)) fn)(P(0));
		case 63: return (uint64) ((int64 (*) (void *, void *)) fn)(P(0), P(1));
		case 64: return ((bool (*) (void *, int, void *, void *)) fn)(P(0), (int) a[1], P(2), P(3));
		case 65: return ((uint32 (*) (void *, bool, void *)) fn)(P(0), a[1] != 0, P(2));
		case 66: return ((bool (*) (void *, uint32, bool, void *, void *)) fn)(P(0), (uint32) a[1], a[2] != 0, P(3), P(4));
		case 67: return SIFT_U64_PTR(((void *(*) (uint32)) fn)((uint32) a[0]));
		case 68: return ((bool (*) (void)) fn)();
		case 69: return SIFT_U64_PTR(((void *(*) (void)) fn)());
		case 70: return V0(((void (*) (int, void *)) fn)((int) a[0], P(1)));
		case 71: return (uint64) (int64) ((int (*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0);
		case 72: return V0(((void (*) (void *, uint32, void *)) fn)(P(0), (uint32) a[1], P(2)));
		case 73: return SIFT_U64_PTR(((void *(*) (void *, int, bool)) fn)(P(0), (int) a[1], a[2] != 0));
		case 74: return V0(((void (*) (void *, void *, void *, int16, void *, void *)) fn)(P(0), P(1), P(2), (int16) (int64) a[3], P(4), P(5)));
		case 75: return V0(((void (*) (void *, void *, void *, int16, void *, void *, void *)) fn)(P(0), P(1), P(2), (int16) (int64) a[3], P(4), P(5), P(6)));
		case 76: return ((bool (*) (uint32, uint32, int, int, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], (int) a[3], P(4));
		case 77: return ((bool (*) (uint32, uint32, int, void *, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], P(3), P(4));
		case 78: return ((bool (*) (void *, uint32, void *, bool)) fn)(P(0), (uint32) a[1], P(2), a[3] != 0);
		case 79: return ((bool (*) (void *, uint32, void *, void *, void *)) fn)(P(0), (uint32) a[1], P(2), P(3), P(4));
		case 80: return V0(((void (*) (void *, uint32, void *, double)) fn)(P(0), (uint32) a[1], P(2), bits_f64(a[3])));
		case 81: return V0(((void (*) (void *, uint32, void *, double, double)) fn)(P(0), (uint32) a[1], P(2), bits_f64(a[3]), bits_f64(a[4])));
		case 82: return V0(((void (*) (void *, void *, double, double)) fn)(P(0), P(1), bits_f64(a[2]), bits_f64(a[3])));
		case 83: return V0(((void (*) (void *, double, double, double, double, void *)) fn)(P(0), bits_f64(a[1]), bits_f64(a[2]), bits_f64(a[3]), bits_f64(a[4]), P(5)));
		case 84: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, void *, void *, double, double, double, void *, double, bool)) fn)(P(0), P(1), P(2), P(3), P(4), P(5), P(6), P(7), bits_f64(a[8]), bits_f64(a[9]), bits_f64(a[10]), P(11), bits_f64(a[12]), a[13] != 0));
		case 85: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, double, double)) fn)(P(0), P(1), P(2), P(3), P(4), P(5), bits_f64(a[6]), bits_f64(a[7])));
		case 86: return f64_bits(((double (*) (void *, void *, uint32, void *, void *, double, double, void *, void *)) fn)(P(0), P(1), (uint32) a[2], P(3), P(4), bits_f64(a[5]), bits_f64(a[6]), P(7), P(8)));
		case 87: return V0(((void (*) (void *, void *, void *, void *, double, double, void *)) fn)(P(0), P(1), P(2), P(3), bits_f64(a[4]), bits_f64(a[5]), P(6)));
		case 88: return V0(((void (*) (void *, void *, int64, bool, bool)) fn)(P(0), P(1), (int64) a[2], a[3] != 0, a[4] != 0));
		case 89: return (uint64) (int64) ((int (*) (uint32, uint32, Datum, void *, void *)) fn)((uint32) a[0], (uint32) a[1], (Datum) a[2], P(3), P(4));
		case 90: return SIFT_U64_PTR(sift_agg_source_open((Oid) a[0], a[1] != 0, AccessShareLock, NULL));
		case 91: return V0(sift_agg_source_close(P(0), a[1] != 0, NoLock));
		case 92: return V0(*(SiftAggCompileSnap *) P(1) = sift_agg_compile_snap(P(0)));
		case 93: return sift_agg_place_date_shift_key(P(0), P(1), P(2), sift_rs_pl_rest_ds_has_var, sift_rs_pl_rest_ds_add_var);
		case 94: return SIFT_U64_PTR(expression_tree_mutator(P(0), (Node *(*) (Node *, void *)) fn, P(1)));
		case 95:
			{
				const AggPlan *p = P(0);
				SiftAggInput bi = {.indexoid = p->relid, .is_table = p->is_table, .nkeys = p->is_table ? p->sch.natts : 0, .part_att = p->tab_att};

				if (!p->is_table && p->index != NULL)
					sift_agg_input_init_info(&bi, p->index);
				return a[3] == 0 ? (uint64) (int64) sift_agg_bq_clause_stage(&bi, P(1)) : a[3] == 1 ? (uint64) (int64) sift_agg_bq_plan_stage(P(2), &bi, P(1)) : a[3] == 2 ? (uint64) sift_agg_bq_vx_stable(&bi, P(1)) : (uint64) sift_agg_pgqual_plan_ok(P(2), &bi, P(1));
			}
		case 96:
			{
				AggPlan    *p = P(0);
				SiftClause *cl = palloc(sizeof(SiftClause));
				SiftBytes	canon;

				sift_bytes_init(&canon, CurrentMemoryContext);
				return sift_agg_clause_make_params(CurrentMemoryContext, P(1), &p->spec, cl, &canon) ? o2(out, 1, (uint64) (int64) sift_freg_add(p->freg, canon.buf, canon.len)) : o2(out, 0, 0);
			}
		case 97: return ((const SiftScopeOps *) P(0))->layout(P(1), (int) a[2], P(3));
		case 98: return SIFT_U64_PTR(sift_agg_resolve_column);
		case 99: return SIFT_U64_PTR(sift_freg_create(CurrentMemoryContext));
		default: return 0;
	}
}

SiftStatus
sift_pl_try_fn(uint32 sig, void *fn, const uint64 *a, int na, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	(void) na;
	SIFT_HOST_TRY(err, st)
	{
		out[0] = pl_try_fn_body(sig, fn, a, out);
	}
	SIFT_HOST_CATCH();
	return st;
}
