/*
 * host_pg/agg_plan_pg_pl_cte.c - Thin PostgreSQL C-API leaf primitives and
 * SIFT_RS_CALL trampolines for CTE planning, grouping sets, lateral inlining,
 * adaptive key routing, and column resolution.
 *
 * All orchestration, AST walking/mutation, loops, and state machines run in Rust.
 * Every throwing PG C-API call runs inside `SIFT_HOST_TRY`.
 */
/* check-memory: allow-allocs planner helpers follow query AST nodes, not table rows */
#include "postgres.h"
#include "access/attmap.h"
#include "datatype/timestamp.h"

#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_proc.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parse_agg.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteHandler.h"
#include "rewrite/rewriteManip.h"
#include "utils/acl.h"
#include "utils/ruleutils.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/datum.h"
#include "agg/distinct/distinct.h"
#include "agg/expr/pg.h"
#include "agg/fuse/safety_int.h"
#include "agg/hybrid/hybrid.h"
#include "agg/int_bounds.h"
#include "agg/jsonb_check.h"
#include "agg/plan/adaptive_keys.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_policy.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/join.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/qual.h"
#include "agg/qual/qual.h"
#include "agg/scope/scope.h"
#include "agg/sort_raises.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists.h"

extern SiftStatus sift_pg_pl_cte_leaf(uint16_t op, const uint64_t *a, uint64_t *o, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_cte_call(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o, SiftErrBuf *err);

typedef struct FieldDesc
{
	uint16_t	off;
	uint8_t		sz, sgn;
} FieldDesc;

typedef struct TreeBuf
{
	uint64_t   *buf;
	size_t		n, cap;
	bool		apply;
} TreeBuf;

typedef struct AdaptiveCx
{
	SIFT_PLANNER_SAVED;
	MemoryContext cx, caller;
	bool		(*runs_agg) (const PlannedStmt *);
} AdaptiveCx;

typedef struct SubxactCx
{
	uint8_t		kind;
	Node	   *n, *out;
	PGFunction	fn;
	Datum		d0, d1, d2, nxt;
	bool		compute_nxt;
} SubxactCx;

typedef struct UnnestMutCx
{
	AggPlan    *p;
	int			in_short;
} UnnestMutCx;

typedef struct NamedCte
{
	CteName		key;
	const CommonTableExpr *cte;
} NamedCte;

#define FD(S, f)		{(uint16_t) offsetof(S, f), (uint8_t) sizeof(((S *) 0)->f), 0}
#define FDS(S, f)		{(uint16_t) offsetof(S, f), (uint8_t) sizeof(((S *) 0)->f), 1}
#define FD0				{0, 0, 0}
#define PL_CALL(op, ...) pl_call0((op), (const uint64_t[]){__VA_ARGS__}, (uint32_t) lengthof(((const uint64_t[]){__VA_ARGS__})))

static const FieldDesc fds[] = {
	FDS(Query, queryId), FD(Query, commandType), FD(Query, rtable), FD(Query, jointree), FD(Query, targetList), FD(Query, setOperations), FD(Query, cteList), FD(Query, groupClause), FD(Query, groupingSets), FD(Query, groupDistinct), FD(Query, windowClause), FD(Query, havingQual),
	FD(Query, distinctClause), FD(Query, hasDistinctOn), FD(Query, sortClause), FD(Query, limitCount), FD(Query, limitOffset), FD(Query, limitOption), FD(Query, hasSubLinks), FD(Query, hasAggs), FD(Query, hasRecursive), FD(Query, hasWindowFuncs), FD(Query, hasTargetSRFs), FD(Query, hasModifyingCTE),
	FD(Query, hasRowSecurity), FD(Query, rowMarks), FD(Query, rteperminfos),
#if PG_VERSION_NUM >= 180000
	FD(Query, hasGroupRTE),
#else
	FD0,
#endif
	FD(RangeTblEntry, rtekind), FD(RangeTblEntry, relid), FD(RangeTblEntry, relkind), FD(RangeTblEntry, inh), FD(RangeTblEntry, lateral), FD(RangeTblEntry, self_reference), FD(RangeTblEntry, security_barrier), FD(RangeTblEntry, inFromCl), FD(RangeTblEntry, jointype), FD(RangeTblEntry, ctelevelsup), FD(RangeTblEntry, ctename), FD(RangeTblEntry, subquery),
	FD(RangeTblEntry, values_lists), FD(RangeTblEntry, functions), FD(RangeTblEntry, tablefunc), FD(RangeTblEntry, tablesample), FD(RangeTblEntry, securityQuals), FD(RangeTblEntry, alias), FD(RangeTblEntry, eref), FD(RangeTblEntry, funcordinality), FD(RangeTblEntry, coltypes), FD(RangeTblEntry, coltypmods), FD(RangeTblEntry, colcollations), FD(RangeTblEntry, joinaliasvars),
#if PG_VERSION_NUM >= 180000
	FD(RangeTblEntry, groupexprs),
#else
	FD0,
#endif
	FD(Alias, aliasname), FD(Alias, colnames), FD(CommonTableExpr, ctename), FD(CommonTableExpr, ctematerialized), FD(CommonTableExpr, cterecursive), FDS(CommonTableExpr, cterefcount), FD(CommonTableExpr, ctequery), FD(JoinExpr, larg), FD(JoinExpr, rarg), FD(JoinExpr, quals), FD(JoinExpr, jointype), FD(JoinExpr, rtindex),
	FD(JoinExpr, alias), FD(JoinExpr, usingClause), FD(FromExpr, fromlist), FD(FromExpr, quals), FD(RangeTblRef, rtindex), FD(SetOperationStmt, op), FD(SetOperationStmt, all), FD(SetOperationStmt, larg), FD(SetOperationStmt, rarg), FD(SetOperationStmt, colTypes), FD(SetOperationStmt, colTypmods), FD(SetOperationStmt, colCollations),
	FD(TargetEntry, expr), FDS(TargetEntry, resno), FD(TargetEntry, resjunk), FD(TargetEntry, ressortgroupref), FD(TargetEntry, resname), FD(Var, varno), FDS(Var, varattno), FD(Var, varlevelsup), FD(Var, vartype), FD(Var, varcollid), FD(Var, varnullingrels), FD(Const, constisnull),
	FD(Const, consttype), FD(Const, constvalue), FD(Aggref, aggfnoid), FD(Aggref, agglevelsup), FD(Aggref, aggkind), FD(Aggref, aggtype), FD(Aggref, aggcollid), FD(Aggref, args), FD(Aggref, aggdirectargs), FD(Aggref, aggfilter), FD(Aggref, aggorder), FD(Aggref, aggdistinct),
	FD(SubLink, subLinkType), FD(SubLink, subselect), FD(SubLink, testexpr), FD(FuncExpr, funcid), FDS(FuncExpr, location), FD(FuncExpr, funcresulttype), FD(FuncExpr, funccollid), FD(FuncExpr, inputcollid), FD(FuncExpr, funcvariadic), FD(FuncExpr, funcretset), FD(FuncExpr, args), FD(OpExpr, opno),
	FD(OpExpr, opfuncid), FD(OpExpr, args), FD(OpExpr, opretset), FD(ScalarArrayOpExpr, opno), FD(ScalarArrayOpExpr, opfuncid), FD(ScalarArrayOpExpr, useOr), FD(ScalarArrayOpExpr, args), FD(BoolExpr, boolop), FD(BoolExpr, args), FD(BooleanTest, booltesttype), FD(BooleanTest, arg), FD(NullTest, nulltesttype),
	FD(NullTest, argisrow), FD(NullTest, arg), FD(RelabelType, arg), FD(CoerceViaIO, arg), FD(CoerceViaIO, resulttype), FD(ArrayCoerceExpr, arg), FD(FieldSelect, arg), FD(SubscriptingRef, refexpr), FD(CoalesceExpr, args), FD(PlaceHolderVar, phexpr), FD(PlaceHolderVar, phlevelsup), FD(PlaceHolderVar, phnullingrels),
	FD(GroupingFunc, agglevelsup), FD(CaseExpr, arg), FD(CaseExpr, args), FD(CaseWhen, expr), FD(RowCompareExpr, opnos), FD(RangeTblFunction, funcexpr), FD(RangeTblFunction, funcparams), FDS(RangeTblFunction, funccolcount), FD(RangeTblFunction, funccolnames), FD(RangeTblFunction, funccoltypes), FD(RangeTblFunction, funccoltypmods), FD(RangeTblFunction, funccolcollations),
	FD(WindowClause, partitionClause), FD(WindowClause, startOffset), FD(WindowClause, endOffset), FD(SortGroupClause, tleSortGroupRef), FDS(SubPlan, plan_id), FD(SubPlan, subLinkType), FD(SubPlan, plan_name), FD(SubPlan, args), FD(SubPlan, parParam), FD(AlternativeSubPlan, subplans), FD(PlannedStmt, planTree), FD(PlannedStmt, rtable),
	FD(PlannedStmt, subplans), FD(Plan, total_cost), FD(Plan, plan_rows), FDS(Plan, plan_width), FD(Plan, parallel_aware), FD(Plan, async_capable), FD(Plan, qual), FD(Plan, targetlist), FD(Plan, lefttree), FD(Plan, righttree), FD(Plan, initPlan), FD(Plan, extParam),
	FD(Scan, scanrelid), FD(Join, jointype), FD(Join, joinqual), FD(Hash, hashkeys), FD(HashJoin, hashclauses), FD(HashJoin, hashkeys), FD(MergeJoin, mergeclauses), FD(NestLoop, nestParams), FD(Agg, aggstrategy), FD(Agg, groupingSets), FD(WindowAgg, startOffset), FD(WindowAgg, endOffset),
	FD(Result, resconstantqual), FD(SubqueryScan, subplan), FDS(CteScan, ctePlanId), FD(IndexScan, indexid), FD(IndexScan, indexqual), FD(IndexScan, indexorderby), FD(IndexOnlyScan, indexid), FD(IndexOnlyScan, indexqual), FD(IndexOnlyScan, indexorderby), FD(CustomScan, custom_plans), FD(CustomScan, custom_relids), FD(CustomScan, custom_exprs),
	FD(Append, appendplans), FD(MergeAppend, mergeplans), FD(BitmapAnd, bitmapplans), FD(BitmapOr, bitmapplans), FD(FunctionScan, functions), FDS(Sort, numCols), FD(Sort, sortOperators), FD(Sort, sortColIdx), FD(IncrementalSort, sort), FD(PlannerInfo, parent_root), FD(PlannerInfo, parse), FD(PlannerInfo, query_level),
	FD(PlannerInfo, simple_rte_array), FD(PlannerInfo, simple_rel_array), FDS(PlannerInfo, simple_rel_array_size), FD(RelOptInfo, relid), FD(RelOptInfo, relids), FD(RelOptInfo, notnullattnums), FD(RelOptInfo, tuples), FDS(RelOptInfo, max_attr), FD(RelOptInfo, indexlist), FD(IndexOptInfo, indexprs), FD(IndexOptInfo, indexkeys), FDS(IndexOptInfo, ncolumns),
	FDS(IndexOptInfo, nkeycolumns), FD(IndexOptInfo, opfamily), FD(IndexOptInfo, sortopfamily), FD(IndexOptInfo, indpred), FD(IndexOptInfo, unique), FD(VariableStatData, rel), FD(ScanMemo, with_queries), FD(CteRead, scannable), FD(CteRead, mat_agg_producer), FD(CteRead, inlined), FDS(CteRead, copies), FDS(CteRead, expanded_copies),
	FD(CteRead, body_copies), FD(CteRead, raises_below), FD(CteRead, raises), FD(CteRead, deps), FD(CteCopies, read), FDS(CteCopies, copies), FD(CteWalk, proof_cx), FD(CteWalk, folded_cache), FD(ScanWalk, rewrite), FD(AggPlan, root), FD(AggPlan, rel), FD(AggPlan, relid),
	FD(AggPlan, is_table), FD(AggPlan, index), FD(AggPlan, colrel), FD(AggPlan, ops), FD(AggPlan, sch), FD(AggPlan, leaves), FD(AggPlan, tab_att), FD(AggPlan, xseed), FD(AggPlan, elem_rel), FD(AggPlan, spec), FD(AggPlan, unmatched_null), FD(AggPlan, pg_derive),
	FD(AggPlan, derive_raises), FD(AggPlan, members), FD(AggPlan, numeric_paths), FDS(AggPlan, pair_doc), FD(AggPlan, why), FD(AggPlan, why_at), FD(AggPlan, generated), FD(AggPlan, generated_loaded), FDS(SiftAggCol, attno), FD(SiftAggCol, typid), FDS(SiftAggCol, scale), FDS(SiftAggCol, jleaf),
	FDS(SiftAggCol, jmember), FD(SiftAggCol, jsonb_cast), FD(SiftAggSpec, jmembers), FD(SiftAggSpec, gen_written), FD(SiftAggSpec, genref), FD(SiftAggExt, unnest), FDS(SiftAggExt, ndims), FDS(SiftAggExt, series.lo), FD(SiftAggExt, resid), FD(SiftAggExt, kexpr), FD(SiftAggExt, jexpr), FD(SiftAggExt, elem.fn),
	FD(SiftAggExt, elem.left), FD(SiftAggExt, elem.semi), FD(SiftAggExt, elem.key), FDS(SiftAggExt, elem.attno), FDS(SiftStoreSchema, natts), FD(SiftStoreSchema, atts), FD(SiftStoreSchema, leaves), FD(SiftStoreSchema, att_first), FD(SiftStoreSchema, att_nleaves), FD(SiftStoreSchema, att_opfamily), FD(SiftColRel, json), FD(SiftAggXDim, mode),
	FD(SiftAggXDim, first_row), FD(SiftAggXDim, probed), FD(CommonTableExpr, ctecolnames), FD(CommonTableExpr, ctecoltypes), FD(CommonTableExpr, ctecoltypmods), FD(CommonTableExpr, ctecolcollations), FDS(CommonTableExpr, location), FD(SiftAggExt, dim), FD(SiftAggExt, on), FD(SiftAggCol, derive), FD(SiftAggCol, collid), FD(SiftAggDerive, kind),
	FD(SiftAggDerive, aux), FDS(SiftAggDerive, src.attno), FDS(SubLink, location), FDS(NullTest, location), FD(CaseTestExpr, typeId), FDS(CaseTestExpr, typeMod), FD(CaseTestExpr, collation), FD(IndexOptInfo, hypothetical), FD(SiftColRel, schema), FD(SiftColRel, first), FD(SiftColRel, nleaves), FD(SiftColRel, stale)
};

static const NodeTag node_tags[] = {
	T_Query, T_RangeTblRef, T_FromExpr, T_JoinExpr, T_SetOperationStmt, T_Var, T_Const, T_Param, T_OpExpr, T_FuncExpr, T_NullTest, T_BoolExpr, T_BooleanTest, T_ScalarArrayOpExpr, T_SubLink,
	T_RelabelType, T_Aggref, T_CoalesceExpr, T_TargetEntry, T_List, T_PlaceHolderVar, T_GroupingFunc, T_RangeTblEntry, T_Invalid, T_CommonTableExpr, T_RangeTblFunction, T_SubPlan, T_AlternativeSubPlan,
	T_WindowFunc, T_CaseExpr, T_CaseWhen, T_CaseTestExpr, T_CoerceViaIO, T_CoerceToDomain, T_ArrayCoerceExpr, T_FieldSelect, T_SubscriptingRef, T_DistinctExpr, T_NullIfExpr, T_RowCompareExpr, T_SQLValueFunction
};

static const NodeTag plan_tags[] = {
	T_HashJoin, T_MergeJoin, T_NestLoop, T_Hash, T_Sort, T_IncrementalSort, T_SubqueryScan, T_Result, T_CteScan, T_Agg, T_WindowAgg, T_Material, T_Gather, T_GatherMerge, T_WorkTableScan, T_ForeignScan,
	T_SeqScan, T_IndexScan, T_IndexOnlyScan, T_CustomScan, T_Append, T_MergeAppend, T_BitmapAnd, T_BitmapOr, T_BitmapHeapScan, T_TidScan, T_TidRangeScan, T_FunctionScan, T_TableFuncScan, T_Limit
};

static uint64_t pl_call(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o)
{
	SIFT_RS_CALL(NULL, sift_rs_pl_cte_call(op, a, na, o, &_sift_eb));
	return o[0];
}

static uint64_t pl_call0(uint16_t op, const uint64_t *a, uint32_t na)
{
	uint64_t	o[8] = {0};
	return pl_call(op, a, na, o);
}

static double pl_call_f64(uint16_t op, const uint64_t *a, uint32_t na)
{
	uint64_t	b = pl_call0(op, a, na);
	double		c;
	memcpy(&c, &b, 8);
	return c;
}

static uint8_t tag_index(NodeTag t, const NodeTag *tbl, size_t n, uint8_t dflt)
{
	for (size_t i = 0; i < n; i++)
		if (tbl[i] == t)
			return (uint8_t) (i + 1);
	return dflt;
}

static uint64_t mem_rw(void *q, uint8_t sz, uint8_t sgn, bool wr, uint64_t v)
{
	if (wr)
	{
		if (sz == 1)
			*(uint8_t *) q = (uint8_t) v;
		else if (sz == 2)
			*(uint16_t *) q = (uint16_t) v;
		else if (sz == 4)
			*(uint32_t *) q = (uint32_t) v;
		else if (sz == 8)
			memcpy(q, &v, 8);
		return 0;
	}
	if (sz == 1)
		return *(const uint8_t *) q;
	if (sz == 2)
		return sgn ? (uint64_t) (int64_t) *(const int16_t *) q : *(const uint16_t *) q;
	if (sz == 4)
		return sgn ? (uint64_t) (int64_t) *(const int32_t *) q : *(const uint32_t *) q;
	if (sz == 8)
		memcpy(&v, q, 8);
	return sz == 8 ? v : 0;
}

static bool walk_step_cb(Node *n, TreeBuf *m)
{
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return false;
}

static Node *mut_step_cb(Node *n, TreeBuf *m)
{
	if (m->apply)
		return m->n < m->cap ? (Node *) (uintptr_t) m->buf[m->n++] : n;
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return n;
}

static void subxact_cb(void *arg)
{
	SubxactCx  *c = (SubxactCx *) arg;
	if (c->kind == 0)
		c->out = eval_const_expressions(NULL, c->n);
	else if (c->kind == 1)
		c->out = (Node *) evaluate_expr((Expr *) c->n, exprType(c->n), exprTypmod(c->n), exprCollation(c->n));
	else
	{
		DirectFunctionCall2(c->fn, c->d1, c->d2);
		if (c->compute_nxt)
			c->nxt = DirectFunctionCall2(c->fn, c->d0, c->d2);
	}
}

static bool run_caught(SubxactCx *cx)
{
	ErrorData  *e;
	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(subxact_cb, cx, NULL, NULL, 0);
	if (e != NULL)
		FreeErrorData(e);
	return e == NULL;
}

static bool leader_only_fn(Oid fid, void *ctx)
{
	(void) ctx;
	return func_parallel(fid) != PROPARALLEL_SAFE;
}

static Node *unnest_elem_mut(Node *n, UnnestMutCx *c)
{
	SiftAggCol	col;
	if (n == NULL)
		return NULL;
	if (!(c->in_short > 0 && agg_node_may_raise(n)) && (IsA(n, FuncExpr) || IsA(n, CoerceViaIO) || IsA(n, CaseExpr)) &&
		sift_agg_unnest_column(c->p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return (Node *) makeVar(c->p->elem_rel->relid, (AttrNumber) (SIFT_AGG_ELEM_VATT + col.slot), col.typid, -1, exprCollation(n), 0);
	return sift_agg_short_mutator(n, (Node *(*)(Node *, void *)) unnest_elem_mut, c, c->p->root, &c->in_short);
}

static int member_vatt_cb(void *arg, const Expr *e, Oid *typid)
{
	uint64_t	o[8] = {0};
	pl_call(83, (const uint64_t[]){SIFT_U64(arg), SIFT_U64(e)}, 2, o);
	if ((int32_t) o[0] != InvalidAttrNumber)
		*typid = (Oid) o[1];
	return (int) (int32_t) o[0];
}

static bool probe_once_stats_hook(PlannerInfo *r, RangeTblEntry *e, AttrNumber a, VariableStatData *v) { return PL_CALL(84, SIFT_U64(r), SIFT_U64(e), (uint64_t) (int64_t) a, SIFT_U64(v)) != 0; }
static bool resolve_datum_col_c(void *c, const Expr *e, bool n, SiftAggCol *o) { return PL_CALL(88, SIFT_U64(c), SIFT_U64(e), n, SIFT_U64(o)) != 0; }

/* =========================================================================
 * 1. Flat PG C-API leaf primitives (`sift_pg_pl_cte_leaf`)
 * ========================================================================= */

static uint64_t eval_pred(uint64_t sub, const uint64_t *a, uint64_t *o)
{
	void	   *p1 = (void *) (uintptr_t) a[1];
	void	   *p2 = (void *) (uintptr_t) a[2];
	void	   *p3 = (void *) (uintptr_t) a[3];
	void	   *p4 = (void *) (uintptr_t) a[4];
	switch (sub)
	{
		case 0: return contain_subplans((Node *) p1);
		case 1: return contain_agg_clause((Node *) p1);
		case 2: return contain_aggs_of_level((Node *) p1, (int) a[2]);
		case 3: return contain_window_function((Node *) p1);
		case 4: return expression_returns_set((Node *) p1);
		case 5: return agg_query_expr_may_raise((Query *) p1, (Node *) p2);
		case 6: return agg_query_qual_may_raise((Query *) p1, (Node *) p2);
		case 7: return agg_query_sorts_raise((Query *) p1);
		case 8: return agg_query_derives_raising((Query *) p1);
		case 9: return agg_query_dropped_may_raise((Query *) p1, (Node *) p2);
		case 10: return agg_query_has_outer_refs((const Query *) p1);
		case 11: return agg_query_reads_rls((const Query *) p1);
		case 12: return agg_query_rte_has_rls((const Query *) p1, (const RangeTblEntry *) p2);
		case 13: return agg_query_one_row((const Query *) p1);
		case 14: return agg_query_has_extern_param((Node *) p1);
		case 15: return agg_cte_query_may_raise((Node *) p1);
		case 16: return agg_cte_query_may_raise_except((Node *) p1, (const List *) p2);
		case 17: return agg_cte_body_expr_may_raise_stack((const List *) p1, (Query *) p2, (Node *) p3, (const List *) p4, a[5] != 0);
		case 18: return agg_aggref_raises((const Aggref *) p1);
		case 19: return agg_aggref_trans_raises((const Aggref *) p1);
		case 20: return agg_limit_raises((Node *) p1);
		case 21: return agg_rte_raises_itself((const RangeTblEntry *) p1);
		case 22: return agg_node_quiet((Node *) p1);
		case 23: return agg_node_has_param((Node *) p1);
		case 24: return agg_node_has_exec_param((Node *) p1);
		case 25: return agg_unplanned_node_may_raise((Node *) p1);
		case 26: return agg_type_user_compared((Oid) a[1]);
		case 27: return agg_sort_raises((List *) p1, (List *) p2);
		case 28: return agg_planned_expr_may_raise((PlannerInfo *) p1, (Node *) p2);
		case 29: return agg_planned_virtual_expr_may_raise((PlannerInfo *) p1, (Node *) p2);
		case 30: return SIFT_U64_PTR(sift_agg_plain_var((const Node *) p1));
		case 31: return SIFT_U64_PTR(sift_agg_ungroup_expr((Query *) p1, (Node *) p2));
		case 32: return sift_agg_has_outer_vars((Node *) p1, (int) a[2]);
		case 33: return sift_agg_has_jsonb_srf((const Query *) p1);
		case 34: return sift_agg_cte_body_exact_bounded((const Query *) p1, (const List *) p2, (const CommonTableExpr *) p3);
		case 35: return sift_agg_cte_drop_restated((SubLink *) p1, (List *) p2);
		case 36: return sift_agg_subplan_is_quiet((const PlannedStmt *) p1, (const Plan *) p2);
		case 37: return sift_gset_having_safe((const Query *) p1);
		case 38: return SIFT_U64_PTR(sift_gset_strip_bounded_arith((Query *) p1, (Node *) p2));
		case 39: return SIFT_U64_PTR(sift_agg_collect_sublinks(p1, (int) a[2]));
		case 40: return check_functions_in_node((Node *) p1, leader_only_fn, NULL);
		case 41: return predicate_refuted_by(list_make1(p1), (List *) p2, false);
		case 42: return SIFT_U64_PTR(get_sortgroupclause_expr((SortGroupClause *) p1, (List *) p2));
		case 43: return SIFT_U64_PTR(expand_grouping_sets(((Query *) p1)->groupingSets, ((Query *) p1)->groupDistinct, (int) a[2]));
		case 44: return sift_const_list((Node *) p1);
		case 45: return SIFT_U64_PTR(make_ands_explicit((List *) p1));
		case 46: return SIFT_U64_PTR(get_relids_in_jointree((Node *) p1, a[2] != 0, a[2] != 0));
		case 47: return SIFT_U64_PTR(add_nulling_relids((Node *) p1, (Relids) p2, (Relids) p3));
		case 48: return sift_agg_expr_has_jsonb((Node *) p1);
		case 49: return sift_agg_jsonb_number_cast((Oid) a[1]);
		case 50: return (uint64_t) sift_agg_class((Oid) a[1]);
		case 51: return SIFT_U64_PTR(sift_agg_placeholder_above_join((Node *) p1));
		case 52: return sift_agg_placeholder_below_join((Node *) p1);
		case 53: return sift_agg_arms_noted();
		case 54: return sift_star_preserves_dim((SiftAggJoinMode) a[1]);
		case 55: return sift_agg_ext_piped((const SiftAggExt *) p1);
		case 56: return sift_agg_pgexpr_exec((const Node *) p1);
		case 57: return SIFT_U64_PTR(sift_agg_elem_reads_as_vars((AggPlan *) p1, (Expr *) p2));
		case 58: return SIFT_U64_PTR(sift_agg_tests_split((AggPlan *) p1, (Expr *) p2));
		case 59: return SIFT_U64_PTR(sift_agg_rel_leaves((const SiftAggRel *) p1));
		case 60: return SIFT_JSON_NULL_CAST_RAISES;
		case 61: return sift_is_agg_scan((const CustomScan *) p1) | (sift_is_agg_scan_excl_join_filter((const CustomScan *) p1) << 1);
		case 62: return get_opcode((Oid) a[1]);
		case 63: return SIFT_U64_PTR(copyObject(p1));
		case 64: return SIFT_U64_PTR(palloc0((Size) a[1]));
		case 65: return SIFT_U64_PTR(pstrdup((const char *) p1));
		case 66: return SIFT_U64_PTR(CurrentMemoryContext);
		case 67: return SIFT_U64_PTR(MemoryContextSwitchTo((MemoryContext) p1));
		case 68: return SIFT_U64_PTR(sift_mem_allocset_create((MemoryContext) p1, "sift cte proof"));
		case 69: return SIFT_U64_PTR(sift_rs_own(CurrentMemoryContext, p1, (void (*)(void *)) (uintptr_t) a[2]));
		case 70:
			SIFT_OUT2(o + 1, sift_limit(agg_derived, SIFT_AGG_MAX_DERIVE), PG_VERSION_NUM >= 180000);
			return sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS);
		case 71:
			SIFT_OUT2(o + 1, (uint64_t) (int64_t) exprTypmod((const Node *) p1), exprCollation((const Node *) p1));
			return exprType((const Node *) p1);
		case 72: return (uint64_t) list_length((const List *) p1);
		case 73: return SIFT_U64_PTR(list_nth((const List *) p1, (int) a[2]));
		case 74: return (uint64_t) (int64_t) list_nth_int((const List *) p1, (int) a[2]);
		case 75: return (uint64_t) list_nth_oid((const List *) p1, (int) a[2]);
		case 76: return SIFT_U64_PTR(lappend((List *) p1, p2));
		case 77: return SIFT_U64_PTR(list_append_unique_ptr((List *) p1, p2));
		case 78: return list_member_ptr((const List *) p1, p2);
		case 79: return SIFT_U64_PTR(list_copy((const List *) p1));
		case 80: return SIFT_U64_PTR(list_copy_tail((const List *) p1, (int) a[2]));
		case 81: return SIFT_U64_PTR(lcons(p1, (List *) p2));
		case 82: return SIFT_U64_PTR(lappend_int((List *) p1, (int) a[2]));
		case 83: return SIFT_U64_PTR(lappend_oid((List *) p1, (Oid) a[2]));
		case 84: return SIFT_U64_PTR(list_insert_nth((List *) p1, (int) a[2], p3));
		case 85: return SIFT_U64_PTR(list_concat((List *) p1, (List *) p2));
		case 86: return SIFT_U64_PTR(list_append_unique_oid((List *) p1, (Oid) a[2]));
		case 87: return bms_is_member((int) a[2], (const Bitmapset *) p1);
		case 88: return bms_is_empty((const Bitmapset *) p1);
		case 89: return (uint64_t) (int64_t) bms_next_member((const Bitmapset *) p1, (int) (int32_t) a[2]);
		case 90: return SIFT_U64_PTR(bms_add_member((Bitmapset *) p1, (int) a[2]));
		case 91: return bms_overlap((const Bitmapset *) p1, (const Bitmapset *) p2);
		case 92: return bms_is_subset((const Bitmapset *) p1, (const Bitmapset *) p2);
		case 93: return (uint64_t) bms_num_members((const Bitmapset *) p1);
		case 94: return SIFT_U64_PTR(bms_copy((const Bitmapset *) p1));
		case 95: return SIFT_U64_PTR(bms_del_member((Bitmapset *) p1, (int) a[2]));
		case 96: return SIFT_U64_PTR(bms_del_members((Bitmapset *) p1, (const Bitmapset *) p2));
		case 97: return SIFT_U64_PTR(bms_union((const Bitmapset *) p1, (const Bitmapset *) p2));
		case 98: return SIFT_U64_PTR(bms_add_members((Bitmapset *) p1, (const Bitmapset *) p2));
		case 99: return SIFT_U64_PTR(bms_make_singleton((int) a[1]));
		case 100: return SIFT_U64_PTR(sift_agg_ptrs_to_list((const void *const *) p1, (uint32) a[2]));
		case 101: return equal(p1, p2);
		case 102: return SIFT_U64_PTR(make_ands_implicit((Expr *) p1));
		case 103: return SIFT_U64_PTR(pull_var_clause((Node *) p1, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS));
		case 104: return SIFT_U64_PTR(pull_varnos(NULL, (Node *) p1));
		case 105: return SIFT_U64_PTR(get_tle_by_resno((List *) p1, (AttrNumber) a[2]));
		case 106: return contain_volatile_functions((Node *) p1);
		case 107: return agg_node_has_outer_ref((Node *) p1, (int) a[2]);
		case 108: return agg_node_may_raise((Node *) p1);
		case 109: return contain_var_clause((Node *) p1);
		case 110: return contain_vars_of_level((Node *) p1, (int) a[2]);
		case 111: return checkExprHasSubLink((Node *) p1);
		case 112: return agg_node_nonstrict((Node *) p1);
		case 113: return SIFT_U64_PTR(pull_vars_of_level((Node *) p1, (int) a[2]));
		case 114: return is_notclause(p1);
		case 115: return SIFT_U64_PTR(get_notclausearg((Expr *) p1));
		case 116: return sift_agg_type_native((Oid) a[1]) | (sift_agg_type_generic((Oid) a[1]) << 1) | (sift_dkey_datum_type((Oid) a[1]) << 2) | (sift_genkey_supported((Oid) a[1]) << 3);
		case 117: return SIFT_U64_PTR(sift_agg_placeholder_strip((Node *) p1));
		case 118: return SIFT_U64_PTR(&lfirst(list_nth_cell((List *) p1, (int) a[2])));
		case 119: return SIFT_U64_PTR(makeNode(Query));
		case 120: return SIFT_U64_PTR(makeNode(RangeTblEntry));
		case 121: return SIFT_U64_PTR(makeNode(CommonTableExpr));
		case 122: return SIFT_U64_PTR(makeNode(SubLink));
		case 123: return SIFT_U64_PTR(makeNode(SetOperationStmt));
		case 124: return SIFT_U64_PTR(makeNode(NullTest));
		case 125: return SIFT_U64_PTR(makeNode(CaseTestExpr));
		case 126: return SIFT_U64_PTR(makeVar((Index) a[1], (AttrNumber) a[2], (Oid) a[3], (int32) a[4], (Oid) a[5], (Index) a[6]));
		case 127: return SIFT_U64_PTR(makeConst((Oid) a[1], -1, InvalidOid, a[2] == 1 ? sizeof(int32) : sizeof(int64), a[2] == 1 ? Int32GetDatum((int32) a[3]) : Int64GetDatum((int64) a[3]), false, true));
		case 128: return SIFT_U64_PTR(makeNullConst((Oid) a[1], (int32) a[2], (Oid) a[3]));
		case 129: return SIFT_U64_PTR(makeBoolConst(a[1] != 0, false));
		case 130: return SIFT_U64_PTR(makeTargetEntry((Expr *) p1, (AttrNumber) a[2], a[3] != 0 ? pstrdup((const char *) p3) : NULL, a[4] != 0));
		case 131: return SIFT_U64_PTR(makeFromExpr((List *) p1, (Node *) p2));
		case 132: return SIFT_U64_PTR(makeBoolExpr((BoolExprType) a[1], (List *) p2, -1));
		case 133: return SIFT_U64_PTR(sift_cte_placeholder_param((Oid) a[1], (int32) a[2], (Oid) a[3]));
		case 134: return SIFT_U64_PTR(makeAlias(pstrdup((const char *) p1), (List *) p2));
		case 135: return SIFT_U64_PTR(makeString(pstrdup((const char *) p1)));
		case 136: return SIFT_U64_PTR(makeInteger((int) a[1]));
		case 137: return SIFT_U64_PTR(makeGroupingSet((GroupingSetKind) a[1], (List *) p2, -1));
		case 138: return SIFT_U64_PTR(sift_agg_rtr((Index) a[1]));
		case 139: return SIFT_U64_PTR(sift_agg_case_when((Node *) p1, (Node *) p2));
		case 140: return SIFT_U64_PTR(sift_agg_single_rel_query((RangeTblEntry *) p1, NIL, (Node *) p2, (List *) p3));
		case 141: return SIFT_U64_PTR(sift_agg_quiet_param((Node *) p1));
		case 142: return SIFT_U64_PTR(table_open((Oid) a[1], (LOCKMODE) a[2]));
		case 143: return SIFT_U64_PTR(RelationGetIndexList((Relation) p1));
		case 144: return SIFT_U64_PTR(index_open((Oid) a[1], AccessShareLock));
		case 145: return SIFT_U64_PTR(make_attrmap((int) a[1]));
		case 146: return SIFT_U64_PTR(expression_planner((Expr *) build_column_default((Relation) p1, (AttrNumber) a[2])));
		case 147: return SIFT_U64_PTR(sift_col_is_index((Relation) p1) ? sift_col_plan_rel((Relation) p1) : NULL);
		case 148: return SIFT_U64_PTR(sift_store_ops_for_oid((Oid) a[1], a[2] != 0));
		case 149: return RelationGetRelid((Relation) p1);
		case 150: return SIFT_U64_PTR(memcpy(p1, p2, (Size) a[3]));
		case 151: return (uint64_t) sizeof(RelOptInfo) | ((uint64_t) sizeof(IndexOptInfo) << 16) | ((uint64_t) sizeof(Query) << 32) | ((uint64_t) sizeof(RangeTblEntry) << 48);
		case 152: return (uint64_t) sizeof(SiftStoreAtt) | ((uint64_t) sizeof(SiftAggXDim) << 16) | ((uint64_t) sizeof(SiftAggDerive) << 32);
		case 153: return ((AdaptiveCx *) p1)->runs_agg((const PlannedStmt *) p2);
		case 154: return ((get_relation_stats_hook_type) p1)((PlannerInfo *) p2, (RangeTblEntry *) p3, (AttrNumber) a[4], (VariableStatData *) (uintptr_t) a[5]);
		case 155: return ((AggPlan *) p1)->ops != NULL && ((AggPlan *) p1)->ops->leaf_holds(((AggPlan *) p1)->relid, ((AggPlan *) p1)->is_table, (int) a[2], (SiftAggClass) a[3]);
		case 156: return ((AggPlan *) p1)->ops->jsonb->path_declared(((AggPlan *) p1)->relid, ((AggPlan *) p1)->is_table, (int) a[2], (List *) p3);
		case 157: return ((AggPlan *) p1)->ops != NULL && ((AggPlan *) p1)->ops->jsonb != NULL ? ((((AggPlan *) p1)->ops->jsonb->unnest_keys ? 1U : 0U) | (((AggPlan *) p1)->ops->jsonb->exact_values ? 2U : 0U) | (((AggPlan *) p1)->ops->jsonb->array_length ? 4U : 0U) | (((AggPlan *) p1)->ops->jsonb->paths_exact != NULL ? 8U : 0U) | (((AggPlan *) p1)->ops->jsonb->path_declared != NULL ? 16U : 0U) | (((AggPlan *) p1)->ops->jsonb->table_elems ? 32U : 0U)) : 0U;
		case 158: return ((AggPlan *) p1)->ops != NULL && ((AggPlan *) p1)->ops->schema((Oid) a[2], a[3] != 0, &((AggPlan *) p1)->sch);
		case 159: return (uint64_t) (uint32_t) (((AggPlan *) p1)->sch.leaves != NULL ? ((AggPlan *) p1)->sch.leaves->cols[((AggPlan *) p1)->sch.att_first[a[2]]].scale : ((AggPlan *) p1)->sch.atts[a[2] - 1].scale);
		case 160: return SIFT_U64_PTR(((AttrMap *) p1)->attnums);
		case 161: return SIFT_U64_PTR(psprintf("the index does not hold the column \"%s\"", get_attname(planner_rt_fetch(((AggPlan *) p1)->rel->relid, ((AggPlan *) p1)->root)->relid, (AttrNumber) a[2], false)));
		case 162: return SIFT_U64_PTR(sift_cte_resolve_values_rtes((Query *) p1, (const List *) p2));
		default: return 0;
	}
}

static uint64_t eval_cols_rel(AggPlan *p, SiftAggCol *co, const Expr *e, const uint64_t *a, uint64_t *o)
{
	SiftAggRel	r = sift_agg_plan_rel(p);
	List	   *path = NIL;
	int			at = 0;
	r.numeric_paths = a[5] != 0;
	switch (a[4])
	{
		case 0: return sift_agg_json_type_col(&r, (const Var *) e, co);
		case 1: return sift_agg_star_column(p, e, co) || sift_agg_unnest_column(p, e, co);
		case 2: return sift_agg_json_read(&r, e, co);
		case 3: return sift_agg_star_joined_col(p, unconstify(Expr *, e), a[5] != 0, co);
		case 4:
			if (!sift_agg_json_map_member(&r, e, co, &path))
				return 0;
			o[1] = SIFT_U64_PTR(path);
			return 1;
		case 5:
			if (!sift_agg_json_doc_att(&r, e, &at))
				return 0;
			SIFT_OUT2(o + 1, (uint64_t) (int64_t) at, (uint64_t) (int64_t) sift_agg_unnest_group_of(&p->leaves, at, a[5] != 0 ? strVal((Node *) (uintptr_t) a[5]) : NULL));
			return 1;
		case 6:
			{
				const SiftColSchema *ls = sift_agg_rel_leaves(&r);
				o[1] = ls != NULL && co->jleaf > 0 ? (uint64_t) ls->cols[co->jleaf - 1].store : 0;
				return ls != NULL && co->jleaf > 0 ? (uint64_t) (uint32_t) ls->cols[co->jleaf - 1].parent : (uint64_t) (uint32_t) -1;
			}
		case 7: return SIFT_U64_PTR(sift_agg_json_vars(&r, e, a[5] != 0, a[6] != 0, member_vatt_cb, p));
		case 8:
			o[0] = SIFT_U64_PTR(sift_agg_doc_chain(e, &path));
			o[1] = SIFT_U64_PTR(path);
			return o[0];
		case 9: return SIFT_U64_PTR(sift_agg_doc_present_var(p, unconstify(Expr *, e), &at));
		case 10: return sift_agg_unnest_column(p, e, co);
		case 11:
			o[1] = co->typid;
			return (uint64_t) (int64_t) sift_agg_col_input_attno(co);
		case 12: return (uint64_t) (int64_t) sift_agg_unnest_test_vatt(p, e);
		default: return 0;
	}
}

static void leaf_datum_cat(uint16_t op, const uint64_t *a, uint64_t *o)
{
	if (op == 10)
	{
		const Const *c = (const Const *) (uintptr_t) a[0];
		if (c == NULL || !IsA(c, Const))
			return;
		SIFT_OUT2(o, c->constisnull, c->consttype);
		if (c->constisnull)
			return;
		if (c->consttype == INT4OID || c->consttype == INT8OID || c->consttype == BOOLOID)
			o[2] = c->consttype == INT4OID ? (uint64_t) (int64_t) DatumGetInt32(c->constvalue) : c->consttype == INT8OID ? (uint64_t) DatumGetInt64(c->constvalue) : DatumGetBool(c->constvalue);
		else if (c->consttype == DATEOID)
			SIFT_OUT2(o + 2, (uint64_t) (int64_t) DatumGetDateADT(c->constvalue), !DATE_NOT_FINITE(DatumGetDateADT(c->constvalue)));
		else if (c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
		{
			o[2] = (uint64_t) DatumGetTimestamp(c->constvalue);
			o[3] = !TIMESTAMP_NOT_FINITE((Timestamp) o[2]);
			o[4] = o[3] ? (uint64_t) (int64_t) DatumGetDateADT(DirectFunctionCall1(timestamp_date, c->constvalue)) : 0;
		}
		else if (c->consttype == INTERVALOID)
		{
			const Interval *iv = DatumGetIntervalP(c->constvalue);
			Interval	z = {0};
			o[3] = !INTERVAL_NOT_FINITE(iv);
			o[4] = o[3] ? (uint64_t) (int64_t) DatumGetInt32(DirectFunctionCall2(interval_cmp, c->constvalue, IntervalPGetDatum(&z))) : 0;
			SIFT_OUT2(o + 5, ((uint64_t) (uint32_t) iv->month << 32) | (uint32_t) iv->day, (uint64_t) iv->time);
		}
		else if (c->consttype == NUMERICOID)
			o[3] = !(numeric_is_nan(DatumGetNumeric(c->constvalue)) || numeric_is_inf(DatumGetNumeric(c->constvalue)));
		else if (c->consttype == TEXTOID && a[1] == 1)
			o[2] = SIFT_U64_PTR(TextDatumGetCString(c->constvalue));
		else if (a[1] == 2)
		{
			o[2] = get_base_element_type(c->consttype);
			if (OidIsValid((Oid) o[2]))
				o[3] = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(c->constvalue)), ARR_DIMS(DatumGetArrayTypeP(c->constvalue))) > 0;
		}
	}
	else if (op == 11)
	{
		if (a[0] <= 1)
		{
			SubxactCx	cx = {.kind = (uint8_t) a[0], .n = (Node *) (uintptr_t) a[1], .out = (Node *) (uintptr_t) a[1]};
			SIFT_OUT2(o, run_caught(&cx), SIFT_U64_PTR(cx.out));
		}
		else if (a[0] == 2)
			SIFT_OUT2(o, a[3] != 0 ? (uint64_t) (int64_t) DatumGetInt32(DirectFunctionCall2(numeric_cmp, ((const Const *) (uintptr_t) a[3])->constvalue, DirectFunctionCall1(int8_numeric, Int64GetDatum(0)))) : 1,
					  (uint64_t) (int64_t) DatumGetInt32(DirectFunctionCall2(numeric_cmp, ((const Const *) (uintptr_t) a[1])->constvalue, ((const Const *) (uintptr_t) a[2])->constvalue)));
		else if (a[0] == 3 || a[0] == 4)
		{
			const Const *c0 = (const Const *) (uintptr_t) a[1];
			const Const *c1 = (const Const *) (uintptr_t) a[2];
			const Const *c2 = (const Const *) (uintptr_t) a[3];
			bool		num = a[0] == 3;
			SubxactCx	cx = {.kind = 2, .fn = num ? numeric_add : ((a[4] & 2) != 0 ? timestamp_pl_interval : timestamptz_pl_interval),
				.d0 = c0->constvalue, .d1 = c1->constvalue, .d2 = c2 != NULL ? c2->constvalue : DirectFunctionCall1(int8_numeric, Int64GetDatum(1)), .compute_nxt = (a[4] & 1) != 0};
			o[0] = run_caught(&cx);
			if (o[0] && (a[4] & 1) != 0)
				SIFT_OUT3(o + 1, num ? (uint64_t) (int64_t) DatumGetInt32(DirectFunctionCall2(numeric_cmp, cx.nxt, c1->constvalue)) : (uint64_t) timestamp_cmp_internal(DatumGetTimestamp(cx.nxt), DatumGetTimestamp(c1->constvalue)),
						  SIFT_U64_PTR(makeConst(num ? NUMERICOID : c0->consttype, -1, InvalidOid, num ? -1 : sizeof(Timestamp), cx.nxt, false, !num)), num ? 0 : (uint64_t) DatumGetTimestamp(cx.nxt));
		}
		else if (a[0] == 5)
		{
			bool		ts = a[1] == 1;
			Datum		u = ((const Const *) (uintptr_t) a[2])->constvalue;
			Datum		t1 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) a[3])));
			Datum		t2 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) a[4])));
			SIFT_OUT3(o, (uint64_t) DatumGetTimestamp(t1), (uint64_t) DatumGetTimestamp(t2), (uint64_t) DatumGetTimestamp(DirectFunctionCall2(ts ? timestamp_pl_interval : timestamptz_pl_interval, t1, ((const Const *) (uintptr_t) a[5])->constvalue)));
		}
	}
	else if (op == 12)
	{
		if (a[0] == 0)
		{
			Oid			fid = (Oid) a[1];
			HeapTuple	tp = OidIsValid(fid) ? SearchSysCache1(PROCOID, ObjectIdGetDatum(fid)) : NULL;
			Form_pg_proc pf = HeapTupleIsValid(tp) ? (Form_pg_proc) GETSTRUCT(tp) : NULL;
			SIFT_OUT2(o, pf != NULL ? ((pf->proisstrict ? 1U : 0U) | (pf->provolatile == PROVOLATILE_IMMUTABLE ? 2U : 0U) | (pf->prolang == SQLlanguageId ? 4U : 0U) | (pf->pronamespace == PG_CATALOG_NAMESPACE ? 8U : 0U) | (sift_agg_jsonb_srf_want_type(fid) != NULL ? 16U : 0U)) : 0U, sift_catalog()->json_build_object_func);
			if (a[2] != 0 && pf != NULL)
				o[2] = strcmp(NameStr(pf->proname), "generate_series") == 0;
			if (HeapTupleIsValid(tp))
				ReleaseSysCache(tp);
		}
		else if (a[0] == 1)
			o[0] = OidIsValid((Oid) a[1]) ? (((Oid) a[1] < FirstNormalObjectId && op_volatile((Oid) a[1]) == PROVOLATILE_IMMUTABLE ? 1U : 0U) | (op_hashjoinable((Oid) a[1], (Oid) a[2]) ? 2U : 0U) | (op_mergejoinable((Oid) a[1], (Oid) a[2]) ? 4U : 0U)) : 0U;
		else if (a[0] == 2)
			SIFT_OUT3(o, a[3] == 1 ? (sift_agg_rel_scannable((Oid) a[1]) ? 4U : 0U) : a[2] == 0 && a[3] == 0 ? ((has_subclass((Oid) a[1]) ? 1U : 0U) | (agg_relid_has_rls((Oid) a[1]) ? 2U : 0U)) : 0U, a[3] == 2 ? get_rel_relam((Oid) a[1]) : 0, a[2] != 0 ? get_atttype((Oid) a[1], (AttrNumber) a[2]) : 0);
		else if (a[0] == 3)
			SIFT_OUT2(o, ((Relation) (uintptr_t) a[1])->rd_index->indisvalid && ((Relation) (uintptr_t) a[1])->rd_rel->relam < FirstNormalObjectId && ((Relation) (uintptr_t) a[1])->rd_index->indnatts > 0, (uint64_t) (int64_t) ((Relation) (uintptr_t) a[1])->rd_index->indkey.values[0]);
		else if (a[0] == 4)
		{
			int64		lo = 0, hi = 0;
			SIFT_OUT3(o, agg_interval_day_bounds((Node *) (uintptr_t) a[1], NIL, NIL, &lo, &hi), (uint64_t) lo, (uint64_t) hi);
		}
		else if (a[0] == 5)
		{
			double		v[4] = {cpu_tuple_cost, seq_page_cost, (double) work_mem, (double) BLCKSZ};
			memcpy(o, v, sizeof(v));
		}
		else if (a[0] == 6)
		{
			TupleDesc	td = RelationGetDescr((Relation) (uintptr_t) a[1]);
			if (a[2] == 0)
				o[0] = (uint64_t) td->natts;
			else
			{
				Form_pg_attribute at = TupleDescAttr(td, (int) a[2] - 1);
				SIFT_OUT4(o, at->attgenerated == ATTRIBUTE_GENERATED_STORED && !at->attisdropped, at->atttypid, (uint64_t) (int64_t) at->atttypmod, at->attcollation);
			}
		}
		else if (a[0] == 7)
		{
			Bitmapset  *ats = NULL;
			pull_varattnos((Node *) (uintptr_t) a[1], 1, &ats);
			SIFT_OUT2(o, SIFT_U64_PTR(ats), (uint64_t) (int64_t) FirstLowInvalidHeapAttributeNumber);
		}
		else if (a[0] == 8)
		{
			bool		wr;
			o[0] = SIFT_U64_PTR(map_variable_attnos((Node *) (uintptr_t) a[1], 1, 0, (AttrMap *) (uintptr_t) a[2], InvalidOid, &wr));
		}
	}
}

static void leaf_host_ops(uint16_t op, const uint64_t *a, uint64_t *o)
{
	if (op == 13)
	{
		if (a[0] == 0)
		{
			const CustomScan *cs = (const CustomScan *) (uintptr_t) a[1];
			List	   *oids = NIL;
			if (sift_has_agg_spec(cs))
			{
				SiftAggSpec *sp = sift_agg_spec_unpack(cs->custom_private, NULL);
				if (OidIsValid(sp->relid))
					oids = list_append_unique_oid(oids, IndexGetRelation(sp->relid, false));
				sift_agg_spec_free(sp);
			}
			else if (sift_is_scope_scan(cs) && cs->custom_private != NIL)
				foreach_ptr(List, sc, (const List *) linitial(cs->custom_private))
					if (OidIsValid(sift_agg_scope_spec_unpack(sc)->relid))
						oids = list_append_unique_oid(oids, IndexGetRelation(sift_agg_scope_spec_unpack(sc)->relid, false));
			o[0] = SIFT_U64_PTR(oids);
		}
		else if (a[0] == 2 || a[0] == 3)
		{
			AdaptiveCx *ac = (AdaptiveCx *) (uintptr_t) a[1];
			bool		frc = a[0] == 2, sf = sift_agg_force;
			void	   *sv = frc ? sift_agg_arms_save() : NULL;
			PlannedStmt *volatile res = NULL;
			MemoryContextSwitchTo(ac->cx);
			if (frc)
				sift_agg_force = true;
			PG_TRY();
			{
				res = sift_hybrid_plan_base(SIFT_PLANNER_REPLAY(ac, (Query *) (uintptr_t) a[2]));
			}
			PG_FINALLY();
			{
				if (frc)
					sift_agg_force = sf;
				MemoryContextSwitchTo(ac->caller);
			}
			PG_END_TRY();
			if (frc)
				sift_agg_arms_restore(sv, NULL, 0, res->planTree->total_cost, ((const PlannedStmt *) (uintptr_t) a[3])->planTree->total_cost);
			o[0] = SIFT_U64_PTR(res);
		}
		else if (a[0] == 4)
			SIFT_OUT2(o, SIFT_U64_PTR(((AdaptiveCx *) (uintptr_t) a[1])->cx), SIFT_U64_PTR(((AdaptiveCx *) (uintptr_t) a[1])->caller));
		else if (a[0] == 5)
		{
			Oid			rid = (Oid) a[2];
			bool		ex;
			RelRead    *rd = hash_search(((ScanMemo *) (uintptr_t) a[1])->rels, &rid, HASH_ENTER, &ex);
			o[0] = ex ? rd->scannable : (rd->scannable = sift_agg_rel_scannable(rid));
		}
		else if (a[0] == 6)
		{
			ScanMemo   *m = (ScanMemo *) (uintptr_t) a[1];
			if (a[2] == 0 && m->ctes == NULL)
			{
				m->ctes = sift_cte_scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
				m->names = sift_cte_scan_memo_table("sift CTE names", sizeof(CteName), sizeof(NamedCte));
			}
			else if (a[2] == 1)
			{
				CteName		k = {.owner = (const Query *) (uintptr_t) a[3]};
				strlcpy(k.name, (const char *) (uintptr_t) a[4], sizeof(k.name));
				((NamedCte *) hash_search(m->names, &k, HASH_ENTER, NULL))->cte = (const CommonTableExpr *) (uintptr_t) a[5];
			}
			else if (a[2] == 2)
			{
				CteKey		k = {(const Query *) (uintptr_t) a[3], (const CommonTableExpr *) (uintptr_t) a[4]};
				bool		ex;
				CteRead    *rd = hash_search(m->ctes, &k, HASH_ENTER, &ex);
				if (!ex)
					*rd = (CteRead) {.key = k, .copies = 1};
				SIFT_OUT2(o, ex, SIFT_U64_PTR(rd));
			}
			else if (a[2] == 3 && m->names != NULL)
			{
				CteName		nm = {.owner = (const Query *) (uintptr_t) a[3]};
				const NamedCte *en;
				strlcpy(nm.name, (const char *) (uintptr_t) a[4], sizeof(nm.name));
				if ((en = hash_search(m->names, &nm, HASH_FIND, NULL)) != NULL)
					SIFT_OUT3(o, SIFT_U64_PTR(en->cte), en->cte->cterecursive, !en->cte->cterecursive ? SIFT_U64_PTR(hash_search(m->ctes, &(CteKey) {nm.owner, en->cte}, HASH_FIND, NULL)) : 0);
			}
		}
		else if (a[0] == 7)
		{
			CteRead    *bd = (CteRead *) (uintptr_t) a[1], *tg = (CteRead *) (uintptr_t) a[2];
			bool		ex;
			CteCopies  *en;
			if (bd->body_copy_index == NULL)
				bd->body_copy_index = sift_cte_scan_memo_table("sift CTE body copies", sizeof(tg), sizeof(CteCopies));
			en = hash_search(bd->body_copy_index, &tg, HASH_ENTER, &ex);
			if (!ex)
			{
				en->copies = 0;
				bd->body_copies = lappend(bd->body_copies, en);
			}
			en->copies = Min(en->copies + (int) a[3], CTE_MAX_COPIES + 1);
		}
		else if (a[0] == 8)
			((ScanWalk *) (uintptr_t) a[1])->mark_cte((Query *) (uintptr_t) a[2], (CommonTableExpr *) (uintptr_t) a[3], (CteRead *) (uintptr_t) a[4], ((ScanWalk *) (uintptr_t) a[1])->rewrite);
		else if (a[0] == 9)
		{
			o[0] = SIFT_U64_PTR(get_relation_stats_hook);
			get_relation_stats_hook = a[1] != 0 ? probe_once_stats_hook : (get_relation_stats_hook_type) (uintptr_t) a[2];
		}
		else if (a[0] == 11)
		{
			const RangeTblEntry *rte = (const RangeTblEntry *) (uintptr_t) a[1];
			VariableStatData *vd = (VariableStatData *) (uintptr_t) a[2];
			vd->statsTuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid), Int16GetDatum((AttrNumber) a[3]), BoolGetDatum(rte->inh));
			vd->freefunc = HeapTupleIsValid(vd->statsTuple) ? ReleaseSysCache : NULL;
			vd->acl_ok = HeapTupleIsValid(vd->statsTuple) && rte->securityQuals == NIL && (pg_class_aclcheck(rte->relid, GetUserId(), ACL_SELECT) == ACLCHECK_OK || pg_attribute_aclcheck(rte->relid, (AttrNumber) a[3], GetUserId(), ACL_SELECT) == ACLCHECK_OK);
		}
	}
	else if (op == 14)
	{
		AggPlan    *p = (AggPlan *) (uintptr_t) a[1];
		SiftAggCol *co = (SiftAggCol *) (uintptr_t) a[2];
		const Expr *e = (const Expr *) (uintptr_t) a[3];
		if (a[0] == 3)
			*co = sift_agg_member_col(&p->spec, (AttrNumber) a[3]);
		else if (a[0] == 4)
			o[0] = eval_cols_rel(p, co, e, a, o);
		else if (a[0] == 5)
		{
			SiftAggResolver rs = {a[4] != 0 && p->elem_rel == NULL ? resolve_datum_col_c : sift_agg_resolve_column, p, a[4] == 0 && p->xseed != NULL && p->xseed->unnest, a[4] != 0 && p->elem_rel != NULL ? p->elem_rel->relid : 0};
			SiftAggDerive *d = (SiftAggDerive *) (uintptr_t) a[2];
			Oid			rt = InvalidOid;
			o[0] = a[4] == 0 ? (sift_agg_derive_of(&rs, unconstify(Expr *, e), a[5] != 0, d, &rt) && (p->xseed == NULL || p->xseed->unnest || sift_agg_derive_vec_typed(d)))
				: sift_agg_pgexpr_derive_of(p->root, &rs, p->rel->relid, unconstify(Expr *, e), a[5] != 0, d, &rt, &p->spec.pgexpr);
			o[1] = rt;
		}
		else if (a[0] == 6)
		{
			UnnestMutCx uc = {p, 0};
			o[0] = SIFT_U64_PTR(unnest_elem_mut((Node *) (uintptr_t) a[2], &uc));
		}
		else if (a[0] == 7)
		{
			if (a[2] == 1)
			{
				Oid			rid = planner_rt_fetch(p->rel->relid, p->root)->relid;
				Node	   *ex;
				sift_agg_placeholder_values(p, p->why_at, &ex);
				ChangeVarNodes(ex, p->rel->relid, 1, 0);
				o[0] = SIFT_U64_PTR(deparse_expression(ex, deparse_context_for(get_rel_name(rid), rid), false, false));
			}
			else
				sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, p->why, (char *) (uintptr_t) a[3], p->rel->tuples);
		}
		else if (a[0] == 8)
		{
			if (a[2] == 1)
				p->leaves = (SiftAggLeaves) {(const SiftColSchema *) (uintptr_t) a[3], (const int *) (uintptr_t) a[4], (const int *) (uintptr_t) a[5], (const bool *) (uintptr_t) a[6]};
			else if (a[2] == 2)
			{
				SiftStoreAtt *dst = (SiftStoreAtt *) (uintptr_t) a[3];
				dst[a[5]] = ((const SiftStoreAtt *) (uintptr_t) a[4])[a[6]];
				dst[a[5]].attno = (AttrNumber) (a[5] + 1);
			}
#ifdef SIFT_TESTING
			else if (a[2] == 4 && sift_test_col_rel_inval)
				RelationCacheInvalidateEntry((Oid) a[3]);
			else if (a[2] == 5)
				sift_col_test_inval((Relation) (uintptr_t) a[3]);
#endif
		}
	}
}

SiftStatus
sift_pg_pl_cte_leaf(uint16_t op, const uint64_t *a, uint64_t *o, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op <= 1)
		{
			TreeBuf		tb = {(uint64_t *) (uintptr_t) a[3], 0, (size_t) a[4], op == 1 && a[5] != 0};
			Node	   *n = (Node *) (uintptr_t) a[0];
			if (op == 0)
			{
				if (a[1] != 0)
					query_tree_walker((Query *) n, walk_step_cb, &tb, (int) a[2]);
				else
					expression_tree_walker(n, walk_step_cb, &tb);
				o[0] = tb.n;
			}
			else
			{
				Node	   *r = a[1] != 0 ? (Node *) query_tree_mutator((Query *) n, mut_step_cb, &tb, (int) a[2]) : expression_tree_mutator(n, mut_step_cb, &tb);
				if (!tb.apply && a[1] == 0 && !IsA(n, List) && r != n && r != NULL)
					pfree(r);
				o[0] = tb.apply ? SIFT_U64_PTR(r) : tb.n;
			}
		}
		else if (op == 2 || op == 3)
			o[0] = a[0] != 0 ? mem_rw((char *) (uintptr_t) a[0] + fds[a[1]].off, fds[a[1]].sz, fds[a[1]].sgn, op == 3, a[2]) : 0;
		else if (op == 4)
			o[0] = SIFT_U64_PTR((char *) (uintptr_t) a[0] + fds[a[1]].off);
		else if (op == 5)
			o[0] = mem_rw((char *) (uintptr_t) a[0] + a[1] * a[2], (uint8_t) a[1], (uint8_t) a[4], a[3] != 0, a[4]);
		else if (op == 6)
		{
			const Node *n = (const Node *) (uintptr_t) a[0];
			SIFT_OUT3(o, n != NULL ? (uint64_t) nodeTag(n) : 0, n != NULL ? tag_index(nodeTag(n), node_tags, lengthof(node_tags), 24) : 0, n != NULL ? tag_index(nodeTag(n), plan_tags, lengthof(plan_tags), 0) : 0);
		}
		else if (op == 7)
			o[0] = eval_pred(a[0], a, o);
		else if (op == 8)
		{
			if (a[0] == 0)
				IncrementVarSublevelsUp((Node *) (uintptr_t) a[1], (int) (int32_t) a[2], (int) (int32_t) a[3]);
			else if (a[0] == 1)
				OffsetVarNodes((Node *) (uintptr_t) a[1], (int) (int32_t) a[2], (int) (int32_t) a[3]);
			else if (a[0] == 2)
				ChangeVarNodes((Node *) (uintptr_t) a[1], (int) a[2], (int) a[3], (int) (int32_t) a[4]);
			else if (a[0] == 3)
				sift_agg_add_nulling_relids((Query *) (uintptr_t) a[1], (Index) a[2], (Relids) (uintptr_t) a[3]);
			else if (a[0] == 4)
				CombineRangeTables(&((Query *) (uintptr_t) a[1])->rtable, &((Query *) (uintptr_t) a[1])->rteperminfos, ((Query *) (uintptr_t) a[2])->rtable, ((Query *) (uintptr_t) a[2])->rteperminfos);
			else if (a[0] == 5)
				pfree((void *) (uintptr_t) a[1]);
			else if (a[0] == 6)
				sift_agg_strip_checked_jsonb_srfs((Query *) (uintptr_t) a[1], (const List *) (uintptr_t) a[2], (const Query *) (uintptr_t) a[3], (const Query *) (uintptr_t) a[4], (const char *) (uintptr_t) a[5]);
			else if (a[0] == 7)
			{
				SiftAggElemRte ex;
				SIFT_OUT2(o, sift_agg_unnest_rte_function((const RangeTblFunction *) (uintptr_t) a[1], (const Expr *) (uintptr_t) a[2], &ex), ex.fn == SAGG_E_EACH || ex.fn == SAGG_E_EACH_TEXT);
			}
			else if (a[0] == 8)
				set_opfuncid((OpExpr *) (uintptr_t) a[1]);
			else if (a[0] == 9)
				list_free((List *) (uintptr_t) a[1]);
			else if (a[0] == 10)
				bms_free((Bitmapset *) (uintptr_t) a[1]);
			else if (a[0] == 11)
				table_close((Relation) (uintptr_t) a[1], NoLock);
			else if (a[0] == 12)
				index_close((Relation) (uintptr_t) a[1], NoLock);
			else if (a[0] == 13)
			{
				CHECK_FOR_INTERRUPTS();
				check_stack_depth();
			}
		}
		else if (op <= 12)
			leaf_datum_cat(op, a, o);
		else
			leaf_host_ops(op, a, o);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* =========================================================================
 * 2. External C entrypoint trampolines (SIFT_RS_CALL -> sift_rs_pl_cte_call)
 * ========================================================================= */

SiftStatus sift_cte_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err)
{
	uint64_t	args[5] = {SIFT_U64(ctx), op, a, b, (uint64_t) (int64_t) c};
	return sift_rs_pl_cte_call(91, args, 5, out, err);
}

SiftAdaptiveBranch sift_agg_adaptive_branch(const PlannerInfo *r) { return (SiftAdaptiveBranch) PL_CALL(1, SIFT_U64(r)); }
PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt, MemoryContext cx, MemoryContext cal, const PlannedStmt *pl, const PlannedStmt *rw, bool (*ra)(const PlannedStmt *))
{
	AdaptiveCx	ac = {SIFT_PLANNER_SAVE, .cx = cx, .caller = cal, .runs_agg = ra};
	return (PlannedStmt *) (uintptr_t) PL_CALL(2, SIFT_U64(&ac), SIFT_U64(parse), SIFT_U64(alt), SIFT_U64(pl), SIFT_U64(rw));
}
bool sift_agg_derived_col(AggPlan *p, Expr *e, bool k, SiftAggCol *c) { return PL_CALL(10, SIFT_U64(p), SIFT_U64(e), k, SIFT_U64(c)) != 0; }
Expr *sift_agg_doc_nulls_as_presence(const AggPlan *p, Expr *e) { return (Expr *) (uintptr_t) PL_CALL(11, SIFT_U64(p), SIFT_U64(e)); }
bool sift_agg_gen_raises(const List *a) { return PL_CALL(12, SIFT_U64(a)) != 0; }
bool sift_agg_pg_derived_col(AggPlan *p, Expr *e, bool k, SiftAggCol *c) { return PL_CALL(13, SIFT_U64(p), SIFT_U64(e), k, SIFT_U64(c)) != 0; }
bool sift_agg_piped_keeps_fact(const AggPlan *p) { return PL_CALL(14, SIFT_U64(p)) != 0; }
bool sift_agg_plan_column(AggPlan *p, const Expr *e, bool n, SiftAggCol *o) { return PL_CALL(15, SIFT_U64(p), SIFT_U64(e), n, SIFT_U64(o)) != 0; }
bool sift_agg_plan_doc_column(const AggPlan *p, const Expr *e, SiftAggCol *o) { return PL_CALL(16, SIFT_U64(p), SIFT_U64(e), SIFT_U64(o)) != 0; }
bool sift_agg_plan_expr_column(AggPlan *p, const Expr *e, SiftAggCol *o) { return PL_CALL(17, SIFT_U64(p), SIFT_U64(e), SIFT_U64(o)) != 0; }
void sift_agg_plan_index(AggPlan *p, Relation r) { PL_CALL(18, SIFT_U64(p), SIFT_U64(r)); }
Expr *sift_agg_plan_json_test(AggPlan *p, const Expr *t, bool v) { return (Expr *) (uintptr_t) PL_CALL(19, SIFT_U64(p), SIFT_U64(t), v, 1); }
Expr *sift_agg_plan_json_vars(AggPlan *p, const Expr *e, bool v) { return (Expr *) (uintptr_t) PL_CALL(19, SIFT_U64(p), SIFT_U64(e), v, 0); }
Oid sift_agg_plan_opfamily(const AggPlan *p, int att) { return (Oid) PL_CALL(20, SIFT_U64(p), (uint64_t) att); }
bool sift_agg_plan_read_column(AggPlan *p, const Expr *e, bool n, SiftAggCol *o) { return PL_CALL(21, SIFT_U64(p), SIFT_U64(e), n, SIFT_U64(o)) != 0; }
Bitmapset *sift_agg_plan_rows_notnull(const AggPlan *p) { return (Bitmapset *) (uintptr_t) PL_CALL(22, SIFT_U64(p)); }
bool sift_agg_plan_table(AggPlan *p, Oid r) { return PL_CALL(23, SIFT_U64(p), r) != 0; }
bool sift_agg_plan_unnest_keys(const AggPlan *p) { return PL_CALL(24, SIFT_U64(p)) != 0; }
bool sift_agg_read_numeric_path(AggPlan *p, const Expr *e, SiftAggCol *o) { return PL_CALL(25, SIFT_U64(p), SIFT_U64(e), SIFT_U64(o)) != 0; }
bool sift_agg_read_of(AggPlan *p, const Expr *e, bool n, SiftAggCol *o) { return PL_CALL(26, SIFT_U64(p), SIFT_U64(e), n, SIFT_U64(o)) != 0; }
bool sift_agg_resolve_column(void *c, const Expr *e, bool n, SiftAggCol *o) { return PL_CALL(27, SIFT_U64(c), SIFT_U64(e), n, SIFT_U64(o)) != 0; }
void sift_agg_single_refused(AggPlan *p) { PL_CALL(28, SIFT_U64(p)); }
void sift_agg_drop_unused_laterals(Query *q) { PL_CALL(30, SIFT_U64(q)); }
bool sift_agg_inline_laterals(Query *q) { return PL_CALL(31, SIFT_U64(q)) != 0; }
bool sift_agg_inline_mappings(Query *q) { return PL_CALL(32, SIFT_U64(q)) != 0; }
bool sift_agg_lateral_raising_ok(Query *q, Index rti, Bitmapset *r) { return PL_CALL(33, SIFT_U64(q), rti, SIFT_U64(r)) != 0; }
bool sift_agg_place_dimension_unnests(Query *q) { return PL_CALL(34, SIFT_U64(q)) != 0; }
void sift_agg_plain_grouping_sets(Query *q) { PL_CALL(35, SIFT_U64(q)); }
bool sift_agg_prune_grouping_sets(Query *q) { return PL_CALL(36, SIFT_U64(q)) != 0; }
bool sift_agg_window_isolates_key(Query *q, Index r, Node *k) { return PL_CALL(37, SIFT_U64(q), r, SIFT_U64(k)) != 0; }
List *sift_cte_collect_deferred_fences(Query *r, const List *d) { return (List *) (uintptr_t) PL_CALL(40, SIFT_U64(r), SIFT_U64(d)); }
Bitmapset *sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *u, bool *ao) { return (Bitmapset *) (uintptr_t) PL_CALL(41, SIFT_U64(q), rti, all, SIFT_U64(u), SIFT_U64(ao)); }
CteDimension sift_cte_dimension_candidate(const CommonTableExpr *c, Query *t) { return (CteDimension) PL_CALL(42, SIFT_U64(c), SIFT_U64(t)); }
bool sift_cte_discover_scans(Node *n, ScanDiscovery *d) { return PL_CALL(43, SIFT_U64(n), SIFT_U64(d->memo), SIFT_U64(&d->has_cte), SIFT_U64(&d->scannable)) != 0; }
MemoryContext sift_cte_enter_proof_cx(CteWalk *w) { return (MemoryContext) (uintptr_t) PL_CALL(44, SIFT_U64(w)); }
bool sift_cte_fact_has_competing_index(const PlannedStmt *s, const Query *p) { return PL_CALL(45, SIFT_U64(s), SIFT_U64(p)) != 0; }
bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool qa) { return PL_CALL(46, SIFT_U64(a), SIFT_U64(q), qa) != 0; }
bool sift_cte_fold_consts(Node *n, Node **out) { return PL_CALL(47, SIFT_U64(n), SIFT_U64(out)) != 0; }
HTAB *sift_cte_folded_cache(void) { return (HTAB *) (uintptr_t) PL_CALL(48, 0); }
Query *sift_cte_folded_query_cached(HTAB *fc, const Query *q) { return (Query *) (uintptr_t) PL_CALL(49, SIFT_U64(fc), SIFT_U64(q)); }
bool sift_cte_func_series_nonempty(const RangeTblFunction *r) { return PL_CALL(50, SIFT_U64(r)) != 0; }
Bitmapset *sift_cte_hit_deferred_fences(const PlannedStmt *s, int n) { return (Bitmapset *) (uintptr_t) PL_CALL(51, SIFT_U64(s), (uint64_t) n); }
void sift_cte_hoist_in_body_and_deps(Query *t, Query *ow, const CommonTableExpr *tg, const List *d, int *h) { *h = (int) PL_CALL(52, SIFT_U64(t), SIFT_U64(ow), SIFT_U64(tg), SIFT_U64(d), (uint64_t) *h); }
bool sift_cte_inlined(const CommonTableExpr *c) { return PL_CALL(53, SIFT_U64(c)) != 0; }
bool sift_cte_join_needs_deferred_fence(const PlannerInfo *r) { return PL_CALL(54, SIFT_U64(r)) != 0; }
bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *c, const CteRead *r, const CteWalk *w) { return PL_CALL(55, SIFT_U64(c), SIFT_U64(w->top), w->scope_only, r->raises, r->raises_below) != 0; }
bool sift_cte_lateral_share_eligible(const CommonTableExpr *c, const Query *ow, const Query *t, const CteRead *r) { return PL_CALL(56, SIFT_U64(c), SIFT_U64(ow), SIFT_U64(t), r->raises, r->raises_below) != 0; }
SiftJoinOrigins *sift_cte_mark_join_origins(Query *q) { return (SiftJoinOrigins *) (uintptr_t) PL_CALL(57, SIFT_U64(q)); }
void sift_cte_move_readers(Query *q) { PL_CALL(58, SIFT_U64(q)); }
bool sift_cte_needs_materialization(const Query *b, const List *d, bool sm) { return PL_CALL(59, SIFT_U64(b), SIFT_U64(d), sm) != 0; }
bool sift_cte_plan_has_repeated_lateral_work(const PlannedStmt *s, ScanMemo *m) { return PL_CALL(60, SIFT_U64(s), SIFT_U64(m)) != 0; }
bool sift_cte_planner_replaces(Node *n, void *cx) { return PL_CALL(61, SIFT_U64(n), SIFT_U64(cx)) != 0; }
List *sift_cte_prepare_filters(Query *q, bool pr) { return (List *) (uintptr_t) PL_CALL(62, SIFT_U64(q), pr); }
bool sift_cte_prepare_safe_queries(const Query *t, const Query *ow, const Query *b, const List *d, bool rb, const List *sq, List **es, bool *fw) { return PL_CALL(63, SIFT_U64(t), SIFT_U64(ow), SIFT_U64(b), SIFT_U64(d), rb, SIFT_U64(sq), SIFT_U64(es), SIFT_U64(fw)) != 0; }
bool sift_cte_probe_once_begin(void) { return PL_CALL(64, 0) != 0; }
void sift_cte_probe_once_end(bool ob) { PL_CALL(65, ob); }
bool sift_cte_probe_once_open(void) { return PL_CALL(66, 0) != 0; }
bool sift_cte_prune_materialized_outputs(Query *q) { return PL_CALL(67, SIFT_U64(q)) != 0; }
bool sift_cte_quals_ec_safe(Node *q, uint8 fl) { return PL_CALL(68, SIFT_U64(q), fl) != 0; }
CteDimension sift_cte_quiet_dimension(const CommonTableExpr *c, Query *t, const Query *ow, const List *sq, HTAB *fc) { return (CteDimension) PL_CALL(69, SIFT_U64(c), SIFT_U64(t), SIFT_U64(ow), SIFT_U64(sq), SIFT_U64(fc)); }
bool sift_cte_readers_raise_alike(Query *t, const Query *ow, const CommonTableExpr *c, HTAB *fc, SiftCteReaders pr, int mc, int *co, const List *sq, bool fw, bool *sa, bool *fj, List **mb, List **fr, List **dr) { return PL_CALL(70, SIFT_U64(t), SIFT_U64(ow), SIFT_U64(c), SIFT_U64(fc), (uint64_t) pr, (uint64_t) (int64_t) mc, SIFT_U64(co), SIFT_U64(sq), fw, SIFT_U64(sa), SIFT_U64(fj), SIFT_U64(mb), SIFT_U64(fr), SIFT_U64(dr)) != 0; }
bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w) { return PL_CALL(71, SIFT_U64(n), SIFT_U64(w->memo), SIFT_U64(w), SIFT_U64(&w->scannable), SIFT_U64(&w->mat_agg_producer), SIFT_U64(&w->copies), SIFT_U64(&w->raises)) != 0; }
bool sift_cte_resolve_rte_values_rows(const Query *q, const RangeTblEntry *r, const List *oq, int d, List **ro) { return PL_CALL(72, SIFT_U64(q), SIFT_U64(r), SIFT_U64(oq), (uint64_t) d, SIFT_U64(ro)) != 0; }
void sift_cte_restore_deferred_fences(const List *f) { PL_CALL(73, SIFT_U64(f), 0); }
void sift_cte_restore_join_origins(PlannedStmt *s, const SiftJoinOrigins *o) { PL_CALL(74, SIFT_U64(s), SIFT_U64(o), 0); }
bool sift_cte_same_join_order(const PlannedStmt *p, const PlannedStmt *r, const SiftJoinOrigins *o) { return PL_CALL(75, SIFT_U64(p), SIFT_U64(r), SIFT_U64(o), 0) != 0; }
HTAB *sift_cte_scan_memo_table(const char *nm, Size k, Size e) { return hash_create(nm, 16, &(HASHCTL) {.keysize = k, .entrysize = e, .hcxt = CurrentMemoryContext}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT); }
bool sift_cte_scope_key(const CommonTableExpr *c, const Query *ow, Query *t, const List *sq, HTAB *fc) { return PL_CALL(76, SIFT_U64(c), SIFT_U64(ow), SIFT_U64(t), SIFT_U64(sq), SIFT_U64(fc)) != 0; }
bool sift_cte_series_nonempty(const Query *q, const List *oq) { return PL_CALL(77, SIFT_U64(q), SIFT_U64(oq)) != 0; }
bool sift_cte_swapped_join_order(const PlannedStmt *p, const PlannedStmt *r, const SiftJoinOrigins *o) { return PL_CALL(75, SIFT_U64(p), SIFT_U64(r), SIFT_U64(o), 1) != 0; }
void sift_cte_tag_deferred_fences(const List *f, const Bitmapset *s) { PL_CALL(73, SIFT_U64(f), 1, SIFT_U64(s)); }
void sift_cte_tag_join_inputs(Query *q, const SiftJoinOrigins *o) { PL_CALL(74, SIFT_U64(q), SIFT_U64(o), 1); }
double sift_cte_tuplestore_cost(const PlannedStmt *s, const List *sn) { return pl_call_f64(78, (const uint64_t[]){SIFT_U64(s), SIFT_U64(sn)}, 2); }
bool sift_cte_union_all(const Node *n) { return PL_CALL(79, SIFT_U64(n)) != 0; }
void sift_cte_wrap_deferred_fences(const List *f, const Bitmapset *w) { PL_CALL(73, SIFT_U64(f), 2, SIFT_U64(w)); }
void sift_cte_wrap_rte_offset_zero(RangeTblEntry *r) { PL_CALL(89, SIFT_U64(r)); }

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
