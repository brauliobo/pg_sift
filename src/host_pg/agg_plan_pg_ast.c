/* check-memory: allow-allocs planner AST/path nodes live in PG statement contexts */
#include "postgres.h"

#include "access/attmap.h"
#include "access/transam.h"

#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_proc.h"
#include "optimizer/appendinfo.h"
#include "optimizer/pathnode.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "parser/parse_coerce.h"
#include "parser/parse_relation.h"

#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/expr/num.h"
#include "agg/first/ffi.h"
#include "agg/gen/gen.h"
#include "agg/hybrid/int.h"
#include "bm25/planner/planner.h"
#include "agg/join/ffi.h"
#include "agg/join/pairs.h"
#include "agg/par/ffi.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/ffi.h"
#include "agg/refuse/int.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/star/ffi.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run_int.h"
#include "agg/stream.h"
#include "agg/test_gucs.h"
#include "agg/two/ffi.h"
#include "agg/win/ffi.h"
#include "col/scope/ffi.h"
#include "agg/bytes.h"
#include "agg/scope/ffi.h"
#include "host_pg/agg_plan_pg.h"

typedef struct ApFieldDesc
{
	uint32_t	off;
	uint8_t		sz;
	uint8_t		sgn;
} ApFieldDesc;

typedef struct ApTreeBuf
{
	uint64_t   *buf;
	size_t		n;
	size_t		cap;
	bool		apply;
} ApTreeBuf;

typedef struct ApCbCtx
{
	void	   *cb;
	void	   *ctx;
	SiftStatus	st;
	SiftErrBuf *err;
} ApCbCtx;

#define FD(S, f)	{(uint32_t) offsetof(S, f), (uint8_t) sizeof(((S *) 0)->f), 0}
#define FDS(S, f)	{(uint32_t) offsetof(S, f), (uint8_t) sizeof(((S *) 0)->f), 1}
#define FDA(S, f)	{(uint32_t) offsetof(S, f), 0, 0}
#define FD0			{0, 0, 0}

/*
 * Universal field descriptor table.
 * Indices 0..317 match `agg::plan::cte::leaf` verbatim; indices 318+
 * cover the remaining PG AST, Plan, Path, RelOptInfo, PlannerInfo, and Sift
 * planner structs across all planner shards.
 */
static const ApFieldDesc ap_fds[] = {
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
	FD(SiftAggDerive, aux), FDS(SiftAggDerive, src.attno), FDS(SubLink, location), FDS(NullTest, location), FD(CaseTestExpr, typeId), FDS(CaseTestExpr, typeMod), FD(CaseTestExpr, collation), FD(IndexOptInfo, hypothetical), FD(SiftColRel, schema), FD(SiftColRel, first), FD(SiftColRel, nleaves), FD(SiftColRel, stale),

	/* 318+: Extended unified PG AST / Planner / Path / Plan / State fields */
	FDS(Var, vartypmod), FD(Var, varnosyn), FDS(Var, varattnosyn), FDS(Var, location), FDS(Const, consttypmod), FDS(Const, constlen), FD(Const, constbyval), FD(Const, constcollid), FD(Param, paramkind), FDS(Param, paramid), FD(Param, paramtype), FDS(Param, paramtypmod),
	FD(Param, paramcollid), FDS(Param, location), FD(OpExpr, opresulttype), FD(OpExpr, opcollid), FD(OpExpr, inputcollid), FDS(OpExpr, location), FD(FuncExpr, funcformat), FDS(BoolExpr, location), FDS(BooleanTest, location), FD(CaseExpr, casetype), FD(CaseExpr, casecollid), FD(CaseExpr, defresult),
	FDS(CaseExpr, location), FD(CaseWhen, result), FDS(CaseWhen, location), FD(ScalarArrayOpExpr, inputcollid), FDS(ScalarArrayOpExpr, location), FD(DistinctExpr, opno), FD(DistinctExpr, opfuncid), FD(DistinctExpr, inputcollid), FD(DistinctExpr, args), FD(RelabelType, resulttype), FDS(RelabelType, resulttypmod), FD(RelabelType, resultcollid),
	FD(CoerceViaIO, resultcollid), FD(CoerceViaIO, coerceformat), FD(PlaceHolderVar, phid), FD(PlaceHolderVar, phrels), FDS(SubLink, location), FD(SubLink, operName), FD(SubPlan, useHashTable), FD(SubPlan, testexpr), FD(SubPlan, setParam), FD(SubPlan, paramIds), FD(SubPlan, startup_cost), FD(SubPlan, per_call_cost),
	FD(Aggref, aggargtypes), FD(Aggref, aggtranstype), FD(Aggref, inputcollid), FD(Aggref, aggstar), FD(Aggref, aggvariadic), FD(Aggref, aggsplit), FDS(Aggref, aggno), FDS(Aggref, aggtransno), FDS(Aggref, location), FD(WindowFunc, winfnoid), FD(WindowFunc, wintype), FD(WindowFunc, wincollid),
	FD(WindowFunc, inputcollid), FD(WindowFunc, args), FD(WindowFunc, aggfilter), FD(WindowFunc, winref), FD(WindowFunc, winstar), FD(WindowFunc, winagg), FDS(WindowFunc, location), FD(WindowClause, winref), FD(WindowClause, orderClause), FDS(WindowClause, frameOptions), FD(GroupingFunc, refs), FD(CoalesceExpr, coalescetype),
	FD(CoalesceExpr, coalescecollid), FDS(CoalesceExpr, location), FD(MinMaxExpr, minmaxcollid), FD(MinMaxExpr, inputcollid), FD(RowCompareExpr, opfamilies), FD(RowCompareExpr, inputcollids), FD(RowCompareExpr, largs), FD(RowCompareExpr, rargs), FD(ArrayExpr, element_typeid), FD(ArrayExpr, elements), FD(ArrayExpr, multidims), FD(RowExpr, args),
	FD(CollateExpr, arg), FD(NullIfExpr, args), FD(SubscriptingRef, refcontainertype), FD(SubscriptingRef, refupperindexpr), FD(SubscriptingRef, reflowerindexpr), FD(SubscriptingRef, refassgnexpr), FD(JsonExpr, formatted_expr), FD(JsonExpr, path_spec), FD(JsonExpr, passing_values), FD(JsonExpr, on_empty), FD(JsonExpr, on_error), FD(JsonBehavior, expr),
	FD(Query, canSetTag), FD(Query, querySource), FDS(Query, stmt_location), FDS(Query, stmt_len), FD(RangeTblEntry, perminfoindex), FDS(RangeTblEntry, joinmergedcols), FD(RangeTblEntry, joinleftcols), FD(RangeTblEntry, joinrightcols), FD(RangeTblEntry, join_using_alias), FD(SetOperationStmt, groupClauses), FD(SortGroupClause, eqop), FD(SortGroupClause, sortop),
	FD(SortGroupClause, nulls_first), FD(SortGroupClause, hashable), FD(RestrictInfo, clause), FD(RestrictInfo, pseudoconstant), FD(RestrictInfo, is_pushed_down), FD(RestrictInfo, is_clone), FD(RestrictInfo, can_join), FD(RestrictInfo, security_level), FD(RestrictInfo, outer_relids), FD(RestrictInfo, required_relids), FD(RestrictInfo, clause_relids), FD(RestrictInfo, left_relids),
	FD(RestrictInfo, right_relids), FD(RestrictInfo, orclause), FD(RestrictInfo, parent_ec), FD(RestrictInfo, hashjoinoperator), FD(RestrictInfo, mergeopfamilies), FD(RestrictInfo, norm_selec), FD(EquivalenceClass, ec_opfamilies), FD(EquivalenceClass, ec_collation), FD(EquivalenceClass, ec_members), FD(EquivalenceClass, ec_sources), FD(EquivalenceClass, ec_relids), FD(EquivalenceClass, ec_has_const),
	FD(EquivalenceClass, ec_has_volatile), FD(EquivalenceClass, ec_broken), FD(EquivalenceMember, em_expr), FD(EquivalenceMember, em_relids), FD(EquivalenceMember, em_is_const), FD(EquivalenceMember, em_is_child), FD(EquivalenceMember, em_datatype), FD(PathKey, pk_eclass), FD(PathKey, pk_opfamily), FD(PathKey, pk_nulls_first), FD(PathTarget, exprs), FDS(PathTarget, width),
	FD(PathTarget, cost.startup), FD(PathTarget, cost.per_tuple), FD(SpecialJoinInfo, min_lefthand), FD(SpecialJoinInfo, min_righthand), FD(SpecialJoinInfo, syn_lefthand), FD(SpecialJoinInfo, syn_righthand), FD(SpecialJoinInfo, jointype), FD(SpecialJoinInfo, ojrelid), FD(SpecialJoinInfo, commute_above_l), FD(SpecialJoinInfo, commute_above_r), FD(SpecialJoinInfo, commute_below_r), FD(AppendRelInfo, parent_relid),
	FD(AppendRelInfo, child_relid), FD(AppendRelInfo, translated_vars), FD(PlannerParamItem, paramId), FDS(NestLoopParam, paramno), FD(NestLoopParam, paramval), FD(GroupPathExtraData, havingQual), FD(JoinPathExtraData, restrictlist), FD(JoinPathExtraData, sjinfo), FD(JoinPathExtraData, inner_unique), FD(PlannerInfo, glob), FD(PlannerInfo, processed_groupClause), FD(PlannerInfo, processed_distinctClause),
	FD(PlannerInfo, processed_tlist), FD(PlannerInfo, eq_classes), FD(PlannerInfo, all_baserels), FD(PlannerInfo, all_query_rels), FD(PlannerInfo, outer_join_rels), FD(PlannerInfo, join_info_list), FD(PlannerInfo, group_pathkeys), FD(PlannerInfo, sort_pathkeys), FD(PlannerInfo, distinct_pathkeys), FD(PlannerInfo, window_pathkeys), FD(PlannerInfo, query_pathkeys), FD(PlannerInfo, placeholder_list),
	FD(PlannerInfo, init_plans), FD(PlannerInfo, plan_params), FD(PlannerInfo, append_rel_list), FD(PlannerInfo, rowMarks), FD(PlannerInfo, agginfos), FD(PlannerInfo, cte_plan_ids), FD(PlannerInfo, hasLateralRTEs), FD(PlannerInfo, hasPseudoConstantQuals), FDS(PlannerInfo, numOrderedAggs), FD(PlannerInfo, qual_security_level), FD(PlannerInfo, limit_tuples), FD(PlannerInfo, tuple_fraction),
	FD(PlannerInfo, planner_cxt), FD(PlannerGlobal, subplans), FD(PlannerGlobal, subroots), FD(PlannerGlobal, relationOids), FD(PlannerGlobal, parallelModeOK), FD(RelOptInfo, reloptkind), FD(RelOptInfo, rtekind), FD(RelOptInfo, baserestrictinfo), FD(RelOptInfo, joininfo), FD(RelOptInfo, pathlist), FD(RelOptInfo, partial_pathlist), FD(RelOptInfo, cheapest_startup_path),
	FD(RelOptInfo, cheapest_total_path), FD(RelOptInfo, reltarget), FD(RelOptInfo, reltablespace), FD(RelOptInfo, pages), FD(RelOptInfo, rows), FD(RelOptInfo, allvisfrac), FD(RelOptInfo, part_rels), FD(RelOptInfo, live_parts), FD(RelOptInfo, part_scheme), FD(RelOptInfo, subroot), FD(RelOptInfo, lateral_relids), FD(RelOptInfo, top_parent),
	FD(RelOptInfo, top_parent_relids), FD(RelOptInfo, consider_parallel), FD(RelOptInfo, has_eclass_joins), FD(RelOptInfo, statlist), FDS(RelOptInfo, min_attr), FD(RelOptInfo, attr_widths), FD(RelOptInfo, baserestrictcost.startup), FD(RelOptInfo, baserestrictcost.per_tuple), FD(IndexOptInfo, indexoid), FD(IndexOptInfo, relam), FD(IndexOptInfo, reltablespace), FD(IndexOptInfo, pages),
	FD(IndexOptInfo, tuples), FD(IndexOptInfo, predOK), FD(IndexOptInfo, immediate), FD(IndexOptInfo, amsearcharray), FD(IndexOptInfo, opcintype), FD(IndexOptInfo, indexcollations), FD(IndexOptInfo, indrestrictinfo), FD(Path, pathtype), FD(Path, parent), FD(Path, pathtarget), FD(Path, param_info), FD(Path, parallel_aware),
	FD(Path, parallel_safe), FDS(Path, parallel_workers), FD(Path, rows), FD(Path, startup_cost), FD(Path, total_cost), FD(Path, pathkeys), FD(ParamPathInfo, ppi_req_outer), FD(ParamPathInfo, ppi_clauses), FD(CustomPath, flags), FD(CustomPath, custom_paths), FD(CustomPath, custom_private), FD(CustomPath, methods),
	FD(JoinPath, jointype), FD(JoinPath, inner_unique), FD(JoinPath, outerjoinpath), FD(JoinPath, innerjoinpath), FD(JoinPath, joinrestrictinfo), FD(HashPath, path_hashclauses), FD(MergePath, path_mergeclauses), FD(MergePath, innersortkeys), FD(IndexPath, indexinfo), FD(IndexPath, indexclauses), FD(IndexClause, rinfo), FDS(IndexClause, indexcol),
	FD(BitmapHeapPath, bitmapqual), FD(BitmapAndPath, bitmapquals), FD(BitmapOrPath, bitmapquals), FD(AppendPath, subpaths), FD(MergeAppendPath, subpaths), FD(SortPath, subpath), FD(ProjectionPath, subpath), FD(MaterialPath, subpath), FD(MemoizePath, subpath), FD(MemoizePath, param_exprs), FD(UniquePath, subpath),
#if PG_VERSION_NUM < 190000
	FD(UniquePath, umethod),
#else
	FD0,
#endif
	FD(SubqueryScanPath, subpath), FD(LimitPath, subpath), FD(LimitPath, limitOffset), FD(LimitPath, limitCount), FD(LockRowsPath, subpath), FD(AggPath, subpath), FD(AggPath, aggstrategy), FD(AggPath, numGroups), FD(GroupPath, subpath), FD(GroupingSetsPath, subpath), FD(GroupingSetsPath, aggstrategy), FD(GroupingSetsPath, rollups),
	FD(WindowAggPath, subpath), FD(WindowAggPath, winclause), FD(GatherPath, subpath), FD(GatherMergePath, subpath), FD(ProjectSetPath, subpath), FD(ModifyTablePath, subpath), FD(RecursiveUnionPath, leftpath), FD(RecursiveUnionPath, rightpath),
#if PG_VERSION_NUM >= 180000
	FD(SetOpPath, leftpath), FD(SetOpPath, rightpath),
#else
	FD(SetOpPath, subpath), FD0,
#endif
	FD(CustomScan, flags), FD(CustomScan, custom_scan_tlist), FD(CustomScan, custom_private), FD(CustomScan, methods), FD(PlannedStmt, commandType), FD(Plan, allParam), FD(IndexScan, indexqualorig), FD(IndexScan, indexorderbyorig), FD(IndexScan, indexorderbyops), FD(IndexScan, indexorderdir), FD(IndexOnlyScan, recheckqual), FD(IndexOnlyScan, indextlist),
	FD(IndexOnlyScan, indexorderdir), FD(BitmapHeapScan, bitmapqualorig), FD(BitmapIndexScan, indexid), FD(Limit, limitOffset), FD(Limit, limitCount), FD(Limit, limitOption), FD(ValuesScan, values_lists), FD(CteScan, cteParam), FD(Join, inner_unique), FD(HashJoin, hashoperators), FD(HashJoin, hashcollations), FD(PlanState, plan),
	FD(PlanState, state), FD(PlanState, instrument), FD(PlanState, qual), FD(PlanState, ps_ExprContext), FD(PlanState, ps_ProjInfo), FD(PlanState, subPlan), FD(PlanState, chgParam), FD(ScanState, ss_currentRelation), FD(CustomScanState, custom_ps), FD(SubqueryScanState, subplan), FD(IndexScanState, iss_RelationDesc), FD(IndexOnlyScanState, ioss_RelationDesc),
	FD(BitmapIndexScanState, biss_RelationDesc), FD(CteScanState, cteplanstate), FD(EState, es_snapshot), FD(EState, es_param_list_info), FD(EState, es_query_cxt), FD(ExprContext, ecxt_scantuple), FD(ExprContext, ecxt_innertuple), FD(ExprContext, ecxt_outertuple), FD(ExprContext, ecxt_per_tuple_memory), FD(ExplainState, analyze), FD(AggPlan, pg_input), FD(AggPlan, out),
	FD(AggPlan, dim_rels), FD(AggPlan, sub_qual), FD(AggPlan, key_quals), FD(AggPlan, tests), FD(AggPlan, test_dims), FD(AggPlan, elem_map), FD(AggPlan, scan_tlist), FD(AggPlan, batch_ok), FD(AggPlan, check_path_avg), FD(AggPlan, elem_stream), FD(AggPlan, kexpr_raises), FD(AggPlan, spec.route),
	FD(AggPlan, spec.ext), FD(AggPlan, spec.nparts), FD(AggPlan, spec.key_share), FD(AggPlan, spec.key_runs), FD(SiftAggSpec, relid), FD(SiftAggSpec, is_table), FD(SiftAggSpec, indexqual), FD(SiftAggSpec, scope_weights), FD(SiftAggSpec, ext), FD(SiftAggSpec, route), FD(SiftAggSpec, exec), FDS(SiftAggSpec, naggs),
	FDS(SiftAggSpec, nkeys), FDS(SiftAggSpec, nsets), FD(SiftAggSpec, tid_range), FD(SiftAggSpec, tid_lo), FD(SiftAggSpec, tid_hi), FD(SiftAggRelSource, reloid), FD(SiftAggRelSource, is_table), FD(SiftAggRelSource, ix), FD(SiftAggRelSource, part_att), FD(SiftAggScopeRoute, next), FD(SiftAggScopeRoute, keys), FD(SiftAggScopeRoute, summary_oid),
	FD(SiftAggResolver, column), FD(SiftAggResolver, ctx), FD(SiftAggResolver, arith_ok), FD(SiftColSchema, ncols), FD(SiftColSchema, connected), FD(SiftColSchema, cols), FD(SiftColRel, natts), FD(SiftStoreOps, zone), FD(SiftStoreOps, order), FD(SiftStoreOps, jsonb), FD(SiftStoreOps, scope), FD(SiftStoreOps, leaf_holds),
	FD(SiftAggAggPrice, range_prune), FD(SiftRefusalCandidate, amoid), FD(SiftRefusalCandidate, indexoid), FD(SiftRefusalCandidate, coverage), FD(SiftRefusalCandidate, linked_ratio), FDS(SiftRefusalCandidate, cube_ordinal), FD(SiftScopeMemoSlot, cx), FD(SiftScopeMemoSlot, used), FD(SiftScopeMemoRing, ring), FD(SiftScopeMemoRing, n), FD(SiftScopeMemoRing, stride),
	FD(PlanState, lefttree), FD(PlanState, righttree), FD(Query, hasForUpdate), FD(Plan, parallel_safe), FD(ScanState, ss_ScanTupleSlot), FD(AggPlan, route_why), FD(PlannerInfo, upper_targets[UPPERREL_GROUP_AGG]),
	FD(AggPlan, pair_src), FDS(AggPlan, dead_dim_idx), FD(AggPlan, dead_dim_startup), FD(AggPlan, dead_dim_total), FD(AggPlan, ext_no_fanout), FD(AggPlan, ext_on_keeps_fact), FD(AggPlan, lift_rows), FD(SiftAggState, spec), FD(SiftAggState, pg_fallback), FD(SiftAggState, css.custom_ps), FD(SiftAggState, css.ss.ss_ScanTupleSlot),
	FDS(AppendState, as_nplans), FD(AppendState, as_syncdone), FD(AppendState, as_pstate), FD(AppendState, appendplans), FD(IncrementalSortPath, spath.subpath), FD(SQLValueFunction, op), FD(SiftStoreOps, conn),
	FD(SiftAggResolver, elem_relid), FD(AggPlan, gen_vars), FDS(AggPlan, jexpr_order), FDS(AggPlan, jexpr_last_order), FD(AggPlan, jexpr_unordered), FD(AggPlan, heap_rows), FD(AggPlan, freg), FD(SiftAggExt, jexpr_row), FD(SiftAggExt, cut_equi_only), FD(SiftAggExt, quals_first), FD(SiftAggExt, empty_reads), FD(SiftAggExt, dim_empty_none),
	FD(SiftAggExt, first_quals), FD(SiftAggExt, row_tests), FDS(SiftAggSpec, nderive), FDS(SiftAggSpec, nfcols), FDS(SiftAggSpec, nfilters), FD(SiftAggSpec, filter), FD(SiftAggSpec, pgexpr), FDS(SiftAggSpec, lock_k), FDS(SiftAggSpec, par_workers), FD(SiftAggSpec, par_strategy), FDS(SiftAggSpec, nord), FD(SiftAggSplitQuals, text),
	FD(SiftAggSplitQuals, has_machine), FD(SiftAggRel, relid), FD(SiftAggRel, table), FD(SiftAggRel, index), FD(SiftAggRel, colrel), FD(SiftAggRel, ops), FD(SiftAggRel, notnull), FD(SiftAggRel, numeric_paths), FD(SiftAggRel, int_casts), FD(Sort, collations), FD(Sort, nullsFirst), FDS(Unique, numCols),
	FD(Unique, uniqColIdx), FD(PlanState, initPlan), FD(SiftStarRadix, parts), FD(SiftStarRadix, nnull), FD(SiftAggPipe, held), FDS(SiftAggState, nsources), FD(SiftAggState, sources), FD(SiftAggExec, item), FD(SiftRsOwned, ptr), FD(EState, es_plannedstmt), FD(EState, es_param_exec_vals), FD(AggGen, spec),
	FD(AggGen, cx), FD(AggGen, tmp), FD(AggGen, as), FD(AggGen, sorted), FD(AggGenAgg, ref), FD(AggGenAgg, rbyval), FDS(AggGenAgg, rlen), FD(AggGenAgg, initnull), FD(AggGenAgg, transtype), FD(AggGenAgg, strict), FD(AggGenAgg, has_combine), FD(AggGenAgg, sort),
	FD(AggGenAgg, mode), FD(AggGenAgg, nsid), FD(AggGenAgg, initval), FD(AggGenAgg, dir), FD(AggGenAgg, dirnull), FD(AggGenAgg, cx), FD(AggGenAgg, hll_vec), FD(SiftStarLazy, cx), FD(SiftStarLazy, dim_cx), FD(SiftStarLazy, probe_cx), FD(SiftStarLazy, snapshot), FD(SiftStarLazy, orig_budget),
	FD(SiftStarLazy, memo_cap), FD(SiftStarLazy, memo_used), FD(SiftStarLazy, memo_arena), FD(SiftStarLazy, memo_arena_used), FD(SiftStarLazy, memo_arena_cap), FD(SiftStarLazy, shared), FD(SiftStarLazy, can_range), FD(SiftStarLazy, shared_pay_mask), FD(SiftStarLazy, slot), FD(SiftStarLazy, best_slot), FD(SiftStarLazy, qual), FD(SiftStarLazy, econtext),
	FDS(SiftStarLazy, npay), FD(SiftStarLazy, heap), FD(SiftStarLazy, index), FD(SiftStarLazy, limit_ps), FD(SiftStarLazy, iss_ps), FD(SiftStarLazy, close_index), FD(SiftStarLazy, shared_hit), FD(SiftStarLazy, range_ge_proc), FD(SiftStarLazy, range_le_proc), FD(SiftStarLazy, memo), FD(SiftStarLazy, rd), FD(SiftStarLazy, spec),
	FD(SiftAggStarRun, qcx), FD(SiftAggStarRun, css), FD(SiftAggStarRun, ps), FD(SiftAggFirstRow, qual), FD(SiftAggScanSrc, index), FD(SiftAggScanSrc, ops), FD(SiftAggCompileSnap, nderive), FD(SiftAggCompileSnap, derive_raises), FD(SiftAggCompileSnap, nfcols), FD(SiftAggCompileSnap, nfilters), FD(SiftAggCompileSnap, nfreg), FD(SiftAggCompileSnap, npgexpr),
	FD(SiftAggCompileSnap, njmembers), FD(SiftAggCompileSnap, jexpr_last_order), FD(SiftAggCompileSnap, jexpr_unordered), FD(SiftAggCompileSnap, heap_rows), FD(SiftStarLazy, idx_col), FD(SiftStarLazy, key_eq_proc), FD(SiftStarLazy, const_skey), FD(SiftStarLazy, pay_attnum), FD(SiftStarLazy, col_to_key), FD(SiftStarLazy, shared_pay_map), FD(SiftStarLazy, spec.qual_nodes), FD(SiftStarLazy, rd.shape),
	FD(PathTarget, sortgrouprefs), FD(SiftAggInput, is_table), FD(SiftAggInput, indexoid), FD(SiftStoreOps, name), FD(AggGenAgg, ordered), FD(AggGenAgg, distinct), FD(ExplainState, verbose), FD(PlaceHolderInfo, ph_eval_at), FD(PlaceHolderInfo, ph_var),
	FD(Aggref, aggpresorted), FD(StatisticExtInfo, kind), FD(RelOptInfo, eclass_indexes), FD(PlannerGlobal, boundParams), FD(RestrictInfo, outer_is_left), FD(RestrictInfo, outer_selec), FD(SpecialJoinInfo, semi_rhs_exprs), FD(SpecialJoinInfo, semi_operators), FD(PlannedStmt, permInfos), FD(SiftAggSpec, set_mask), FD(SiftAggSpec, derived_preagg), FD(SiftAggSpec, derived_list_preagg),
	FD(SiftAggSpec, text_indexoid), FD(SiftAggSpec, text_queries), FD(SiftAggSpec, marker), FD(SiftAggSpec, vqual), FDS(SiftAggExt, elem.group_leaf), FD(SiftAggExt, elem.image), FD(SiftAggExt, rcol), FD(SiftAggExt, series.type), FD(SiftAggExt, series.left), FDS(SiftAggExt, series.step), FDS(SiftAggExt, series.hi), FD(AggPlan, in_filter),
	FD(AggPlan, key_bit), FD(AggPlan, scan), FD(AggPlan, text), FD(AggPlan, text_queries), FD(AggPlan, text_quals), FD(AggPlan, score_ok), FD(AggPlan, no_rewrite), FD(AggPlan, par_only), FD(SiftTextQual, like), FD(SiftTextQual, negate), FD(SiftTextQual, shape), FD(SiftTextQual, bytes),
	FD(SiftTextQual, len), FD(SiftTextQual, needle), FD(SiftAggCall, kind), FD(SiftAggCall, sep), FD(SiftAggCall, arg.typid), FDS(SiftAggCall, arg.jleaf), FD(SiftRefusalNote, slug), FD(SiftRefusalNote, candidate_oid), FD(CteWalk, memo), FD(CteWalk, top), FD(CteWalk, scope_only), FD(CteWalk, union_collapsed),
	FD(CteWalk, keep_materialized), FD(CteWalk, safe_queries), FD(CteWalk, fence_rtes), FD(CteWalk, deferred_fence_rtes), FD(CteWalk, hoist_reads), FD(CteWalk, join_origins), FD(CteWalk, full_join_order_needed), FD(CteWalk, serial_append_needed), FD(CteWalk, union_exact_bounded), FD(CteWalk, union_raising_rels), FD(CteWalk, materialized_agg), FD(CteWalk, scope_dimensions),
	FD(CteWalk, plain_dimension), FD(CteWalk, materialized_lateral), FD(CteWalk, share_lateral), FD(CteWalk, lateral_share_eligible), FD(CteWalk, shared_lateral_names), FDS(CteWalk, found), FDS(CteWalk, scope_keys), FDS(CteWalk, hoisted), FD(SiftAggJoinShape, fact), FD(SiftAggJoinShape, resid), FD(SiftAggJoinShape, series), FD(SiftAggJoinShape, elem),
	FD(SiftAggJoinShape, elem_left), FDS(SiftAggJoinShape, nd), FDS(SiftAggStep, us), FD(SiftAggStep, zone), FD(SiftAggFuseArm, spec), FDS(SiftAggFuseArm, lead_att), FD(SiftAggFuseArm, quals), FD(SiftAggFuseArm, jsonqual), FD(SiftAggFuseArm, may_union), FDS(SiftAggFuseArm, key_set.n), FD(SiftAggFuseCohort, same_keys), FDS(SiftAggFuseCohort, narms),
	FDS(SiftAggFuseCohort, union_keys.n), FDS(SiftAggMarker, ord), FDS(SiftAggMarker, member_col), FD(SiftAggMarker, keys), FD(SiftAggMarker, why), FD(SiftAggMarker, left), FD(SiftAggMarker, router), FD(SiftAggMarker, qual), FD(SiftAggMarker, members), FD(SiftAggMarker, units_skipped), FD(ScopePlan, root), FD(ScopePlan, fact),
	FD(ScopePlan, leaf), FD(ScopePlan, index), FD(ScopePlan, leaf_index), FD(ScopePlan, summary_index), FD(ScopePlan, irel), FD(ScopePlan, summary), FD(ScopePlan, ops), FD(ScopePlan, scope), FD(ScopePlan, table_opfamily), FDS(ScopePlan, bin_qual_meas), FD(ScopePlan, bin_qual_mask), FD(ScopePlan, bin_band_expr),
	FD(ScopePlan, has_distinct_agg), FD(ScopePlan, spec.map_each), FDS(ScopePlan, spec.nbin_bands), FDS(ScopePlan, spec.bin_band_meas), FD(ScopePlan, spec.bin_band_vals), FDS(ScopePlan, spec.naggs), FDS(ScopePlan, spec.ncols), FD(ScopePlan, spec.has_dim_usage), FD(ScopePlan, spec.map_agg_mask), FDS(ScopePlan, spec.nlookups), FD(ScopePlan, spec.by_member), FD(ScopePlan, spec.by_key),
	FD(ScopePlan, spec.by_month), FDS(ScopePlan, spec.ngroup_dims), FDS(ScopePlan, spec.nkey_rel_groups), FD(ScopePlan, spec.grouped_const), FD(ScopePlan, spec.member_rollup), FDS(ScopePlan, spec.nperiods), FDS(ScopePlan, spec.ntopk_dims), FD(ScopePlan, spec.list_cube), FD(ScopePlan, spec.map_meas), FD(ScopePlan, spec.period_labels), FD(ScopePlan, spec.topk_dim_exprs), FD(ScopePlan, spec.map_slot_vals),
	FD(ScopePlan, spec.lc_filter_vals), FDS(ScopePlan, layout.member_col), FD(SiftAggWindowSpec, partsort), FD(SiftAggWindowSpec, winx), FD(SiftAggAggPrice, rows_in_units), FD(SiftAggAggPrice, granule_rows), FD(SiftAggScopeRoute, share), FD(SiftAggScopeRoute, why), FD(SiftCardStatsView, n_sample), FD(SiftCardStatsView, total_granules), FD(SiftCardStatsView, ncols), FD(SiftAggSpec, nparts),
	FD(AggInfo, aggrefs), FDS(AggInfo, transno), FD(GroupingFunc, args), FDS(GroupingFunc, location), FD(ScopeSpec, summary_oid), FDS(ScopeSpec, ntopk_dims), FD(ScopeSpec, list_cube), FDS(ScopeSpec, nbin_bands), FD(ScopeSpec, topk_dim_exprs), FD(ScopeSpec, map_slot_vals), FD(ScopeSpec, bin_band_vals), FD(ScopeSpec, lc_filter_vals),
	FD(ScopeSpec, map_meas), FD(ScopeSpec, period_labels), FDS(ScopeSpec, nperiods), FDS(SiftAggXDim, nkeys), FD(SiftAggXDim, fsrc), FD(SiftAggXDim, kx), FD(SiftAggXDim, fatt), FD(SiftAggCol, src), FDS(SiftAggCol, dim), FD(SiftAggJoinDim, on), FD(SiftAggJoinDim, rel), FDS(SiftAggJoinDim, nkeys),
	FD(SiftAggJoinDim, probe), FD(SiftAggJoinShape, dim), FDS(SiftStarLazy, spec.nkeys), FDS(SiftStarLazy, spec.nconst), FD(SiftStarLazy, spec.dir), FDA(SiftAggFuseCohort, arms), FD(SiftAggFuseCohort, union_keys.span), FD(SiftAggScanArm, spec), FD(SiftAggScanSrc, heap), FDS(SiftScopeSpecs, n), FD(SiftScopeSpecs, s), FD(SiftScopeSpec, key_name),
	FDS(SiftScopeLayout, member_col), FD(SiftScopeLeg, rel), FD(SiftScopeLeg, via_rel), FDS(SiftScopeLeg, key), FD(ScopePlan, spec.col), FD(ScopePlan, spec.agg), FD(ScopePlan, spec.bin_band_masks), FDS(SiftAggCall, fclause), FDS(SiftAggCall, arg.attno), FD(CteRead, key.owner), FD(CteRead, key.cte), FD(AggPlan, series_rel),
	FD(SiftAggSpec, jsonqual), FD(IndexOptInfo, indextlist),
	FD(SiftStoreOps, schema), FD(SiftStoreOps, cached_open), FD(SiftStoreOps, preagg), FD(SiftStoreOps, hybrid), FD(SiftStoreOps, range_prune), FD(SiftJsonbOps, path_declared), FD(SiftJsonbOps, exact_values), FD(SiftJsonbOps, path_casts), FD(SiftJsonbOps, int_casts),
	FD(SiftJsonbOps, key_exists), FD(SiftJsonbOps, key_presence), FD(SiftJsonbOps, key_leaf), FD(SiftJsonbOps, member_leaf), FD(SiftJsonbOps, unnest_run), FD(SiftJsonbOps, unnest_two_level), FD(SiftScopeOps, readable), FD(SiftScopeOps, readiness), FD(SiftScopeOps, derived_readiness), FD(SiftScopeOps, nscopes), FD(SiftScopeOps, derived_layout), FD(SiftScopeOps, build_router),
	FD(SiftScopeOps, build_member_router), FD(SiftScopeOps, router_counts), FD(SiftScopeOps, router_nparts), FD(SiftScopeOps, router_intersect), FD(SiftScopeOps, router_equal), FD(SiftScopeOps, route_key), FD(SiftScopeOps, route_member), FD(SiftScopeOps, key_rows), FD(SiftScopeOps, route_share_est), FD(SiftScopeOps, members_covered), FD(SiftScopeOps, topk_window_in_reach), FD(SiftScopeOps, key_summary_state),
	FD(SiftScopeOps, ring_col), FD(SiftScopeOps, exec), FD(SiftScopeOps, key_members), FD(SiftScopeOps, probe_members), FD(SiftZoneOps, compile_quals), FD(SiftZoneOps, bind_quals), FD(SiftZoneOps, quals_keys), FD(SiftZoneOps, scan_table), FD(SiftZoneOps, scan_run), FD(SiftZoneOps, table_json), FD(SiftPreaggOps, answered), FD(SiftPreaggOps, keeps_cubes),
	FD(SiftOrderOps, lead_att), FD(SiftConnOps, conn), FD(SiftConnOps, proof), FD(SiftHybridOps, numeric_keys), FD(SiftHybridOps, fold_begin), FD(SiftHybridOps, fold_cols), FD(SiftHybridOps, fold_end), FD(SiftHybridOps, fold_batch_scored), FD(SiftHybridOps, survey), FD(SiftHybridOps, scan), FD(SiftHybridOps, table_has_preds), FD(SiftAggJoinDim, rels),
	FD(SiftAggJoinDim, mode), FD(SiftAggJoinDim, key), FD(SiftAggJoinDim, kopno), FD(SiftAggJoinDim, kcoll), FD(SiftAggGuardDim, rels), FD(SiftAggGuardDim, mode), FDS(SiftAggGuardDim, nkeys), FD(SiftAggGuardDim, keys), FDS(SiftAggXDim, npay),
	FD(SiftAggXDim, scope_summary_oid), FDS(SiftAggXDim, scope_ord), FD(SiftAggXDim, scope_keys), FD(SiftAggXDim, kcol), FD(SiftAggXDim, kres), FD(SiftAggXDim, ftype), FD(SiftAggExt, test_inits),
	FD(SiftAggSpec, part_finish), FD(SiftAggSpec, serial_because), FD(SiftAggScanSrc, router), FD(SiftAggScanSrc, keys), FDS(SiftAggScanSrc, nkeys),
	FD(SiftAggScanSrc, rtkeys), FDS(SiftAggScanSrc, nrt), FD(SiftAggScanSrc, spec), FD(SiftAggScanSrc, quals), FD(SiftRefusalNote, arm), FD(SiftRefusalNote, reason), FD(SiftRefusalNote, candidate), FD(SiftRefusalNote, candidate_name), FD(SiftRefusalNote, candidate_am), FDS(SiftRefusalNote, cube_ordinal), FD(SiftRefusalNote, scan_cost), FD(SiftRefusalNote, normal_cost),
	FD(SiftRefusalNote, coverage), FD(SiftRefusalNote, linked_ratio), FD(SiftScopeSpec, fk), FD(SiftScopeSpec, rel), FD(SiftScopeSpec, joined), FD(SiftScopeSpec, via), FD(SiftScopeSpec, cols), FDS(SiftScopeSpec, max_multiplicity), FD(SiftScopeSpec, text), FD(SiftScopeRel, schema), FD(SiftScopeRel, name), FD(SiftScopeRel, a),
	FD(SiftScopeRel, b), FD(SiftScopeRel, index_name), FD(SiftAggWindowSpec, part_slot), FD(SiftAggWindowSpec, ord_slot), FD(SiftAggWindowSpec, part_collid), FD(SiftAggWindowSpec, ord_collid), FD(SiftAggWindowSpec, ps.ord), FD(SiftAggWindowSpec, ps.part_slot), FD(SiftAggWindowSpec, win.funcs), FD(SiftAggWindowSpec, arg_slot), FD(SiftAggWindowSpec, arg2_slot), FD(SiftAggWindowSpec, arg_typid),
	FD(SiftAggWindowSpec, res_typid), FD(SiftAggWindowSpec, arg_scale), FD(ScopeSpec, key_rel_groups), FD(ScopeSpec, topk_dims), FD(ScopeSpec, period_shift), FD(ScopeSpec, lookups), FD(ScopeSpec, lookup_groups), FD(ScopeSpec, col), FD(ScopeSpec, bound_strat), FD(ScopeSpec, agg), FDS(ScanKeyData, sk_flags), FDS(ScanKeyData, sk_attno),
	FD(ScanKeyData, sk_strategy), FD(ScanKeyData, sk_subtype), FD(ScanKeyData, sk_collation), FD(ScanKeyData, sk_argument), FD(IndexRuntimeKeyInfo, scan_key), FD(IndexRuntimeKeyInfo, key_expr), FD(IndexRuntimeKeyInfo, key_toastable), FD(TupleTableSlot, tts_values), FD(TupleTableSlot, tts_isnull), FD(TupleTableSlot, tts_tupleDescriptor), FD(TupleTableSlot, tts_tid), FD(SiftAggPgExpr, econtext),
	FD(SiftAggPgExpr, restype), FD(SiftAggPgExpr, isnull), FD(SiftAggPgExpr, vals), FDS(SiftAggPgExpr, nin), FD(SiftAggPgExpr, result_cx), FD(SiftAggPipe, dim), FD(SiftAggPipe, found), FD(SiftAggPipe, nparts), FD(SiftAggPipe, part), FD(SiftCardStatsView, n_scope), FD(SiftCardStatsView, total_live_rows), FD(SiftColCardStats, flags),
	FD(SiftColCardStats, total_rows), FD(SiftColCardStats, null_rows), FDS(SiftColCardStats, min_i64), FDS(SiftColCardStats, max_i64), FD(SiftColCardStats, zone_overlap_ratio), FD(SiftColCardStats, ndv_est), FD(SiftAggSource, next), FD(SiftAggSource, skip), FD(SiftAggSource, fetch), FD(SiftAggSource, close), FD(SiftAggSource, raise), FD(ForeignKeyCacheInfo, conoid),
	FD(ForeignKeyCacheInfo, conrelid), FD(ForeignKeyCacheInfo, confrelid), FDS(ForeignKeyCacheInfo, nkeys), FD(ForeignKeyCacheInfo, conkey), FD(ForeignKeyCacheInfo, confkey), FD(FormData_pg_aggregate, aggtransfn), FD(FormData_pg_aggregate, aggfinalfn), FD(FormData_pg_aggregate, aggcombinefn), FD(FormData_pg_aggregate, aggserialfn), FD(FormData_pg_aggregate, aggdeserialfn), FD(FormData_pg_aggregate, aggtranstype), FD(FormData_pg_aggregate, aggfinalextra),
	FD(FormData_pg_class, relam), FD(FormData_pg_class, relkind), FD(FormData_pg_class, reltuples), FD(FormData_pg_class, relpages), FD(FormData_pg_index, indrelid), FDS(FormData_pg_index, indnatts), FDS(FormData_pg_index, indnkeyatts), FD(FormData_pg_index, indisvalid), FD(FormData_pg_index, indisready), FD(FormData_pg_index, indislive), FD(FormData_pg_index, indkey), FD(RelationData, rd_rel),
	FD(RelationData, rd_att), FD(RelationData, rd_index), FD(RelationData, rd_indam), FD(RelationData, rd_opfamily), FD(RelationData, rd_opcintype), FD(RelationData, rd_indoption), FD(RelationData, rd_indcollation), FD(IndexAmRoutine, amgettuple), FD(IndexAmRoutine, amsearcharray), FD(AggGenAgg, tbyval), FDS(AggGenAgg, tlen),
	FD(AggGenAgg, has_final), FDS(AggGenAgg, nfinal), FDS(AggGenAgg, ndirect), FD(AggGenAgg, tfc), FD(AggGenAgg, ffc), FD(AggGenAgg, cfc), FD(AggGenAgg, sfc), FD(AggGenAgg, dfc), FD(AggGenAgg, combinefn.fn_strict), FD(AggGenAgg, finalfn.fn_strict),
	FD(SiftAggGroup, spec), FDS(SiftAggGroup, nsets), FD(SiftAggGroup, off), FD(SiftAggGroup, set), FD(SiftStarDim, shape.kcls), FD(SiftStarDim, shape.null_safe), FD(SiftStarDim, shape.date_to_ts_mask), FD(SiftStarDim, shape.dim_date_to_ts_mask),
	FD(SiftStarDim, exact), FD(SiftStarDim, nexact), FD(SiftAggCol, jleaf), FD(ScopePlan, scan_spec), FD(ScopePlan, spec.relid), FD(ScopePlan, spec.is_table), FD(SiftColDef, name), FDS(SiftColDef, attno), FD(SiftColDef, kind), FD(SiftColDef, type), FD(SiftColDef, path), FDS(SiftColDef, parent),
	FD(ScopeSpec, relid), FD(ScanMemo, ctes), FD(ScanMemo, names), FD(ScanMemo, rels), FD(CteRead, body_copy_index), FD(ScopePlan, fact_tlist), FD(ScopePlan, scan_top), FDS(ScopePlan, spec.member_col), FDS(AggPlan, sch.natts), FD(AggPlan, dim_pexpr), FD(SiftAggSpec, part_is_table), FDS(SiftAggSpec, part_ncols),
	FD(SiftAggSpec, part_attno), FD(AttrMap, attnums), FD(SiftColDef, store), FD(SiftColDef, flags), FDS(SiftColDef, scale), FD(SiftAggRel, table), FD(SiftAggRel, reloid), FD(SiftAggRel, index), FD(SiftAggRel, ops), FD(SiftAggRel, numeric_paths), FD(SiftAggRel, int_casts), FD(ReturnSetInfo, setResult),
	FD(ReturnSetInfo, setDesc), FD(FunctionCallInfoBaseData, resultinfo), FD(SiftAggRecFn, desc), FD(SiftAggRecFn, vtype), FD(SiftAggRecFn, econtext), FD(SiftAggRecFn, slot), FD(SiftAggRecFn, rsinfo.setResult), FD(SiftAggCardQuery, q.preds), FD(SiftAggCardQuery, q.npreds), FDS(SiftAggCardQuery, q.lead_col), FD(SiftAggCardQuery, q.has_uncovered), FD(SiftAggCardQuery, preds),
	FD(SiftAggCardQuery, eq), FD(SiftAggCardQuery, rest), FD(SiftAggCardQuery, vals), FD(SiftAggCardQuery, nvals), FD(SiftAggCardQuery, cap), FD(SiftCardPred, vals), FD(SiftCardPred, nvals), FD(AggPlan, tab_att), FD(SiftAggSpec, derive), FDS(SiftAggInCol, scale), FD(RawStmt, stmt), FD(SiftColDef, lane),
	FD(SiftAggSplitQuals, machine), FDS(TupleDescData, natts), FDS(AggPlan, elem_ord_attno), FD(AggPlan, in_filter_case), FD(String, sval), FD(SiftStarLazy, iscan), FD(SiftStarLazy, range_iscan), FDS(SiftStarLazy, spec.ntb), FD(SiftAggFirstRow, ps), FD(SiftAggFirstRow, heap), FD(AggState, tmpcontext), FD(PlanState, instrument),
#if PG_VERSION_NUM >= 190000
	FD(NodeInstrumentation, ntuples), FD(NodeInstrumentation, nfiltered1), FD(NodeInstrumentation, nfiltered2), FD(NodeInstrumentation, nloops),
#else
	FD(Instrumentation, ntuples), FD(Instrumentation, nfiltered1), FD(Instrumentation, nfiltered2), FD(Instrumentation, nloops),
#endif
	FD(BitmapIndexScanState, biss_RelationDesc), FD(BitmapAndState, bitmapplans), FDS(BitmapAndState, nplans), FD(BitmapOrState, bitmapplans), FDS(BitmapOrState, nplans), FD(SiftBatchSel, n_active), FD(SiftBatchSel, all_active), FD(SiftAggFuseArm, key_set.span),
	FD(ScopeTopkDim, quals), FDS(SiftAggSpec, nord), FD(SiftAggScanArm, gate), FD(SiftAggSpec, exec), FD(SiftAggExec, ps), FD(PlanState, state), FD(EState, es_query_cxt), FD(EState, es_param_list_info), FD(EState, es_range_table), FD(ExprContext, ecxt_per_tuple_memory), FD(ExprContext, ecxt_scantuple), FD(ExprContext, ecxt_innertuple), FD(ExprContext, ecxt_param_list_info),
	FD(SiftArrQuery, kind), FD(SiftArrQuery, has_null), FD(SiftArrQuery, n), FD(SiftArrQuery, seen), FD(SiftPar, sh), FD(SiftPar, area), FD(SiftIndexState, dir), FDS(ParallelContext, nworkers), FD(ParallelContext, seg), FD(SiftAggParShape, prefix_bytes), FD(SiftAggParShape, leader_bytes), FD(SiftAggParShape, shared_bytes),
	FD(SiftAggParShape, mem_budget), FD(SiftAggParOwner, grant), FD(SiftAggParOwner, launch), FD(SiftAggParDsmHdr, magic), FD(SiftAggParDsmHdr, seg_handle), FD(SiftAggParDsmHdr, escalated), FD(SiftAggScanStats, rows), FD(SiftAggScanStats, heap_vet_rows), FD(SiftHybridRun, stats.bridge_tids), FD(SiftHybridRun, stats.rows_emitted), FD(SiftHybridStore, host), FD(SiftHybridStore, hot_chains),
	FD(SiftHybridStore, exact_quals), FD(SiftHybridStore, arg), FD(SiftHybridStore, scan_quals), FD(SiftHybridStore, scan_bridge), FD(EState, es_query_dsa), FD(EState, es_snapshot), FDS(SiftAggSpec, naggs), FD(SiftAggSpec, groups_est), FD(SiftVec, data), FD(SiftVec, all_valid), FD(SiftVec, valid), FD(SiftBatchSel, n_raw),
	FD(SiftBatchSel, mask), FD(SiftStarDim, arena), FD(SiftStarDim, col), FD(SiftStarDim, len), FD(SiftStarPush, kind), FD(SiftStarPush, nkeys), FDS(SiftStarPush, lo), FDS(SiftStarPush, hi), FD(SiftStarPush, keys), FD(SiftStarPush, rows), FD(SiftStarLazy, tb_ssup), FD(SiftStarLazy, rd.pay),
	FD(AggGen, spec), FD(AggGen, cx), FD(AggGen, as), FD(AggGen, tmp), FD(AggGen, agg), FD(AggGen, sorted), FDS(AggGenAgg, j), FD(AggGenAgg, spec), FD(AggGenAgg, ref), FDS(AggGenAgg, nargs), FDS(AggGenAgg, ntrans), FD(AggGenAgg, arg),
	FD(AggGenAgg, hyp), FD(AggGenAgg, sorted), FD(AggGenAgg, pertrans.aggref), FD(AggGenAgg, peragg.aggref), FD(AggGenAgg, transfn), FD(AggGenAgg, finalfn), FD(AggGenAgg, combinefn), FD(AggGenAgg, serialfn), FD(AggGenAgg, deserialfn), FD(AggGenAgg, transtype), FD(AggGenAgg, initnull), FD(AggGenAgg, transfn.fn_strict),
	FD(AggGenAgg, has_combine), FD(AggGenAgg, rbyval), FDS(AggGenAgg, rlen), FD(AggGenAgg, strict), FD(AggGenArg, varies), FD(AggGenArg, typid), FD(SiftAggSpec, agg), FD(AggAcc, v0), FDS(AggAcc, n), FDA(FunctionCallInfoBaseData, args), FD(SiftAggRecFn, vio), FD(SiftAggRecFn, vin),
	FD(SiftAggRecFn, vfn), FD(SiftAggRecFn, empty_path), FD(SiftAggRecFn, flinfo), FD(SiftAggRecFn, rsinfo), FD(SiftVec, type), FD(SiftVec, nan), FD(SiftAggSpec, exec), FD(ScanState, ss_currentRelation), FD(PlanState, plan), FD(PlanState, initPlan), FD(PlanState, subPlan), FD(Plan, initPlan),
	FD(ExplainState, deparse_cxt), FDS(SiftAggRecFn, ncols), FDS(SiftAggRecFn, ord_slot), FDS(SiftAggRecFn, kind_slot), FD(SiftAggRecFn, ord), FD(SiftAggRecFn, type), FD(SiftAggRecFn, typlen), FD(SiftAggRecFn, typbyval), FD(SiftAggRecFn, present), FD(SiftAggRecFn, fn), FD(SiftAggRecFn, vread), FD(SiftAggRecFn, member),
	FD(SiftAggRecFn, mkey), FD(SiftAggRecFn, mkeylen), FD(SiftAggRecFn, has_late), FD(SiftAggRecFn, need_val), FD(SiftAggRecFn, jb), FD(SiftAggRecFn, jit), FD(SiftAggRecFn, jrem), FD(SiftAggRecFn, elem_jbv), FD(SiftAggRecFn, val), FD(SiftAggRecFn, val_null), FD(SiftAggRecFn, key), FD(EState, es_rteperminfos),
	FD(RTEPermissionInfo, checkAsUser), FD(SortSupportData, ssup_cxt), FD(SortSupportData, ssup_collation), FD(SortSupportData, ssup_nulls_first), FD(SiftStarLazy, qual), FD(SiftStarLazy, memo_cap), FD(SiftStarLazy, memo), FD(SiftStarLazy, memo_arena_cap), FD(SiftStarLazy, memo_arena), FD(SiftStarLazy, rd.shape), FD(SiftStarLazy, rd.key), FD(StarCell, cls),
	FD(StarCell, native), FD(SiftStarRow, pay_i), FD(SiftStarRow, pay_p), FD(SiftStarRow, pay_len), FD(SiftStarRow, pay_null), FD(SiftHybridBatch, tid), FD(SiftHybridBatch, cols), FD(SiftHybridBatch, score), FD(SiftHybridBatch, n), FD(SiftHybridBatch, vm_trusted), FD(SiftHybridBatch, vm_arg), FD(SiftColRel, first),
	FD(SiftColDef, lanes), FD(SiftAggParDsmHdr, mem_budget), FD(SiftAggParDsmHdr, coord_off), FD(SiftAggParEngine, scan_morsel), FD(SiftAggParEngine, scan_unmatched), FD(PlannerGlobal, boundParams), FD(Query, rteperminfos), FD(RangeTblEntry, relkind), FD(RangeTblEntry, rellockmode), FD(RangeTblEntry, inFromCl), FD(PlannerInfo, parse), FD(PlannerInfo, glob),
	FD(PlannerInfo, query_level), FD(PlannerInfo, planner_cxt), FDS(PlannerInfo, wt_param_id), FD(PlannerInfo, join_domains), FD(RelationData, rd_id), FD(SiftAggFirstRow, qual),
	FD(SiftAggCol, jtype), FD(SiftAggCol, jint), FDS(SiftAggCol, slot), FD(SiftAggSpec, key), FD(SiftAggBudget, total), FD(SiftAggBudget, reserved), FD(SiftBytes, len), FD(SiftCardStatsView, cols), FD(SiftCardStatsView, ensure_col), FD(HashPath, jpath.jointype), FD(HashPath, jpath.path.parallel_aware), FD(HashPath, jpath.outerjoinpath),
	FD(HashPath, jpath.innerjoinpath), FD(MergePath, outersortkeys),
#if PG_VERSION_NUM >= 180000
	FDS(Plan, disabled_nodes),
#else
	FD0,
#endif
	FD(SiftStarShape, sparse), FD(SiftStarShape, mode), FDS(SiftStarShape, nkeys), FD(SiftStarShape, kcls), FD(SiftStarShape, null_safe), FD(SiftStarShape, date_to_ts_mask), FD(SiftStarShape, dim_date_to_ts_mask), FD(SiftStarDim, bytes), FD(SiftStarDim, peak_bytes), FD(SiftScopeOps, upper_paths), FD(SiftScopeOps, topk_paths), FD(SiftOrderOps, walk_rows),
};

static const uint16 ap_sizes[] = {
	sizeof(AggPlan), sizeof(SiftRefusalNote), sizeof(SiftScopeSpecs), sizeof(SiftScopeSpec), sizeof(SiftScopeRel), sizeof(CteWalk), sizeof(SiftAggJoinShape), sizeof(SiftAggGuardDim), sizeof(SiftStarLazy), sizeof(SiftAggSpec),
	sizeof(SiftClause), sizeof(SiftAggRecFn), sizeof(ScopeKeyGroup), sizeof(ScopeTopkDim), sizeof(Interval), sizeof(ScopeLookupJoin), sizeof(ScopeLookupGroup), sizeof(SiftAggCall), sizeof(SiftWinPsKey), sizeof(SiftWinFuncSpec),
	sizeof(ScanKeyData), sizeof(IndexRuntimeKeyInfo), sizeof(SiftArrQuery), sizeof(SiftAggMarker), sizeof(SiftAggScanArm), sizeof(AggGenAgg), sizeof(AggGenArg), sizeof(SiftScopeLeg), sizeof(SiftAggJoinDim), sizeof(SiftAggXDim),
	sizeof(SiftAggCol), sizeof(SiftAggScanSrc), sizeof(FmgrInfo), sizeof(SiftColDef), sizeof(SiftStoreSchema), sizeof(SiftCardPred), sizeof(SiftAggCardQuery), sizeof(SortSupportData), sizeof(LazyMemoEntry), sizeof(StarCell), sizeof(SiftColCardStats), sizeof(SiftRsSpecialJoin), sizeof(SiftScopeLayout)
};

#define AP_AST_TAGS(X) \
	X(Query) X(RangeTblRef) X(FromExpr) X(JoinExpr) X(SetOperationStmt) X(Var) X(Const) X(Param) X(OpExpr) X(FuncExpr) X(NullTest) X(BoolExpr) X(BooleanTest) X(ScalarArrayOpExpr) X(SubLink) X(RelabelType) X(Aggref) X(CoalesceExpr) X(TargetEntry) X(List) X(PlaceHolderVar) X(GroupingFunc) X(RangeTblEntry) \
	X(Invalid) X(CommonTableExpr) X(RangeTblFunction) X(SubPlan) X(AlternativeSubPlan) X(WindowFunc) X(CaseExpr) X(CaseWhen) X(CaseTestExpr) X(CoerceViaIO) X(CoerceToDomain) X(ArrayCoerceExpr) X(FieldSelect) X(SubscriptingRef) X(DistinctExpr) X(NullIfExpr) X(RowCompareExpr) X(SQLValueFunction) X(RestrictInfo) X(String) X(MinMaxExpr) X(JsonExpr) \
	X(ArrayExpr) X(SpecialJoinInfo) X(PlannerParamItem) X(NestLoopParam) X(CollateExpr) X(RowExpr) X(IntList) X(OidList) X(XidList) X(Integer) X(Float) X(Boolean) X(ConvertRowtypeExpr) X(NamedArgExpr) X(CurrentOfExpr) X(NextValueExpr) X(SortGroupClause) X(WindowClause) X(BitString) X(SelectStmt) X(ExecuteStmt)
#define AP_PLAN_TAGS(X) \
	X(HashJoin) X(MergeJoin) X(NestLoop) X(Hash) X(Sort) X(IncrementalSort) X(SubqueryScan) X(Result) X(CteScan) X(Agg) X(WindowAgg) X(Material) X(Gather) X(GatherMerge) X(WorkTableScan) X(ForeignScan) X(SeqScan) X(IndexScan) X(IndexOnlyScan) X(CustomScan) X(Append) X(MergeAppend) X(BitmapAnd) X(BitmapOr) X(BitmapHeapScan) \
	X(TidScan) X(TidRangeScan) X(FunctionScan) X(TableFuncScan) X(Limit) X(SampleScan) X(ValuesScan) X(BitmapIndexScan) X(SubqueryScanState) X(CustomScanState) X(IndexScanState) X(IndexOnlyScanState) X(BitmapIndexScanState) X(BitmapHeapScanState) X(SeqScanState) X(Memoize) X(Unique) X(NestLoopState) X(LimitState) X(AppendState) X(CteScanState) X(Group) X(ProjectSet) X(BitmapAndState) X(BitmapOrState)
#if PG_VERSION_NUM < 190000
#define AP_UPPER_UNIQUE(X) X(UpperUniquePath)
#else
#define AP_UPPER_UNIQUE(X) X(Invalid)
#endif
#define AP_PATH_TAGS(X) \
	X(Path) X(IndexPath) X(BitmapHeapPath) X(BitmapAndPath) X(BitmapOrPath) X(TidPath) X(TidRangePath) X(SubqueryScanPath) X(ForeignPath) X(CustomPath) X(NestPath) X(MergePath) X(HashPath) X(AppendPath) X(MergeAppendPath) X(GroupResultPath) X(MaterialPath) X(MemoizePath) X(UniquePath) \
	X(GatherPath) X(GatherMergePath) X(ProjectionPath) X(ProjectSetPath) X(SortPath) X(IncrementalSortPath) X(GroupPath) AP_UPPER_UNIQUE(X) X(AggPath) X(GroupingSetsPath) X(MinMaxAggPath) X(WindowAggPath) X(SetOpPath) X(RecursiveUnionPath) X(LockRowsPath) X(ModifyTablePath) X(LimitPath)

#define AP_AST_CODE(tag) AP_AST_##tag,
#define AP_PLAN_CODE(tag) AP_PLAN_##tag,
#define AP_PATH_CODE(tag) AP_PATH_##tag,
#define AP_AST_SLOT(tag) [T_##tag].ast = AP_AST_##tag,
#define AP_PLAN_SLOT(tag) [T_##tag].plan = AP_PLAN_##tag,
#define AP_PATH_SLOT(tag) [T_##tag].path = AP_PATH_##tag,
enum { AP_AST_NONE, AP_AST_TAGS(AP_AST_CODE) };
enum { AP_PLAN_NONE, AP_PLAN_TAGS(AP_PLAN_CODE) };
enum { AP_PATH_NONE, AP_PATH_TAGS(AP_PATH_CODE) };
typedef struct ApTagCodes
{
	uint8		ast;
	uint8		plan;
	uint8		path;
} ApTagCodes;

static const ApTagCodes ap_tags[] = {
	AP_AST_TAGS(AP_AST_SLOT)
	AP_PLAN_TAGS(AP_PLAN_SLOT)
	AP_PATH_TAGS(AP_PATH_SLOT)
};

typedef struct ApLayout
{
	const ApFieldDesc *fields;
	size_t		nfields;
	const ApTagCodes *tags;
	size_t		ntags;
	uint8		invalid;
} ApLayout;

extern const ApLayout sift_ap_layout;
const ApLayout sift_ap_layout = {
	ap_fds, lengthof(ap_fds), ap_tags, lengthof(ap_tags), AP_AST_Invalid
};

void
sift_ap_planner_settings(ApPlannerSettings *out)
{
	*out = (ApPlannerSettings) {CurrentMemoryContext, TopTransactionContext, (sift_enable_agg ? 1ULL : 0ULL) | (sift_agg_force ? 2ULL : 0ULL) | (sift_agg_scope ? 4ULL : 0ULL) | (sift_agg_exact_float ? 8ULL : 0ULL) | (sift_parallel_scan ? 16ULL : 0ULL) | (parallel_leader_participation ? 32ULL : 0ULL) | (sift_planning_without_sift_agg ? 64ULL : 0ULL) | (SIFT_JSON_NULL_CAST_RAISES ? 128ULL : 0ULL) | (enable_nestloop ? 256ULL : 0ULL) | (enable_indexscan ? 512ULL : 0ULL) | (enable_hashagg ? 1024ULL : 0ULL) | (enable_hashjoin ? 2048ULL : 0ULL) | (enable_seqscan ? 4096ULL : 0ULL) | (sift_explain_refusals ? 8192ULL : 0ULL) | (sift_refuse_notice ? 16384ULL : 0ULL) | (sift_refuse_count ? 32768ULL : 0ULL) | ((debug_parallel_query != DEBUG_PARALLEL_OFF) ? 65536ULL : 0ULL), (uint64) sift_work_budget(), (uint64) sift_cache_scan_bytes(), ap_f64_u64(parallel_tuple_cost), (uint64) BLCKSZ | ((uint64) SIFT_BLK_PAGES << 32), (uint64) PG_VERSION_NUM | ((uint64) (uint32) sift_format_version << 32), work_mem, max_parallel_workers_per_gather, effective_cache_size, sift_agg_par_min_rows, cpu_operator_cost, cpu_tuple_cost, cpu_index_tuple_cost, seq_page_cost, random_page_cost, parallel_setup_cost};
}

void
sift_ap_expression_limits(ApExpressionLimits *out)
{
	*out = (ApExpressionLimits) {(uint64) sift_limit(agg_case_conds, SIFT_AGG_MAX_CASE), (uint64) sift_limit(arith_tokens, SIFT_ARITH_MAX_TOKENS), (uint64) sift_limit(arith_stack, SIFT_ARITH_MAX_STACK), (uint64) sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS), (uint64) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K), (uint64) sift_limit(agg_lock_k, SIFT_LOCK_MAX_K), (uint64) sift_limit(lateral_union_arms, SIFT_LATERAL_UNION_MAX_ARMS), (uint64) sift_limit(lateral_union_distinct, SIFT_LATERAL_UNION_MAX_DISTINCT)};
}

void
sift_ap_plan_limits(ApPlanLimits *out)
{
	*out = (ApPlanLimits) {(uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS), (uint64) sift_limit(agg_derived, SIFT_AGG_MAX_DERIVE), (uint64) sift_limit(vexpr_in_elems, SIFT_VEXPR_MAX_IN_ELEMS), (uint64) sift_limit(route_memo_entries, SIFT_ROUTE_MEMO_MAX), (uint64) sift_limit(scope_member_array_max, MaxAllocSize - ARR_OVERHEAD_NONULLS(1)), (uint64) FirstNormalObjectId, (uint64) (uint32) INNER_VAR | ((uint64) (uint32) OUTER_VAR << 32), (uint64) (uint32) INDEX_VAR | ((uint64) (uint32) FirstLowInvalidHeapAttributeNumber << 32)};
}

void
sift_ap_planner_constants(ApPlannerConstants *out)
{
	*out = (ApPlannerConstants) {UPPERREL_GROUP_AGG, UPPERREL_DISTINCT, UPPERREL_ORDERED, UPPERREL_FINAL, (uint64) JOIN_UNIQUE_OUTER | ((uint64) (GetDatabaseEncoding() == PG_UTF8) << 16) | ((uint64) pg_database_encoding_max_length() << 24), (uint64) sizeof(RelOptInfo) | ((uint64) sizeof(IndexOptInfo) << 16) | ((uint64) sizeof(Query) << 32) | ((uint64) sizeof(RangeTblEntry) << 48), (uint64) sizeof(SiftStoreAtt) | ((uint64) sizeof(SiftAggXDim) << 16) | ((uint64) sizeof(SiftAggDerive) << 32)};
}

void
sift_ap_plan_methods(ApPlanMethods *out)
{
	*out = (ApPlanMethods) {unconstify(CustomPathMethods *, &sift_agg_group_path_methods), unconstify(CustomScanMethods *, &sift_agg_plan_methods), unconstify(CustomScanMethods *, &sift_agg_ordered_plan_methods), unconstify(CustomPathMethods *, sift_agg_push_methods())};
}

void
sift_ap_path_settings(ApPathSettings *out)
{
	*out = (ApPathSettings) {T_DistinctExpr, T_CustomScan, T_NullIfExpr, T_SeqScan, T_ValuesScan, T_IndexOnlyScan, enable_sort | ((uint64) enable_mergejoin << 1) | ((uint64) enable_nestloop << 2) | ((uint64) enable_indexscan << 3) | ((uint64) (debug_parallel_query != DEBUG_PARALLEL_OFF) << 4) | ((uint64) sift_enable_scan << 5) | ((uint64) SIFT_JSON_NULL_CAST_RAISES << 6) | ((uint64) (sift_planner_epoch & 0xFFFFFFFFULL) << 32), disable_cost, parallel_tuple_cost, sift_f2_granule_rows()};
}

void
sift_ap_store_settings(ApStoreSettings *out)
{
	*out = (ApStoreSettings) {(uint64) SIFT_BLK_PAGES | ((uint64) sift_limit(num_factors, SIFT_VN_MAX_FACTORS) << 16) | ((uint64) sift_limit(star_join_parts, STAR_MAX_PARTS) << 32), (uint64) sizeof(SiftAggSlot64) | ((uint64) sizeof(AggAcc) << 16) | ((uint64) sizeof(SiftAggRecHdr) << 32) | ((uint64) SIFT_RADIX_CHUNK_SIZE << 48), sift_catalog()->match_op, sift_catalog()->match_func, sift_catalog()->match_idx_func, (uint64) (uint32) sift_format_version, (uint64) sift_ap_semi_planning(), (uint64) (uint32) sizeof(SiftArrQuery)};
}

void
sift_ap_scan_settings(ApScanSettings *out)
{
	*out = (ApScanSettings) {sift_catalog()->col_am, sift_catalog()->scope_am, sift_catalog()->tbl_am, sift_catalog()->preagg_am, sift_catalog()->proj_am, sift_catalog()->score_func, sift_catalog()->max_score_func, (uint64) sift_enable_col_scan | ((uint64) parallel_leader_participation << 1) | ((uint64) sift_explain_refusals << 2) | ((uint64) (sift_limit(pivot_filters, SIFT_PIVOT_MAX_FILTERS) & 0xFFFF) << 8) | ((uint64) (sift_limit(agg_text_arms, SIFT_AGG_TEXT_MAX_ARMS) & 0xFFFF) << 24) | ((uint64) (sift_limit(win_offset, SIFT_WIN_MAX_OFFSET) & 0xFFFF) << 40), NBuffers, hash_mem_multiplier};
}

void sift_ap_set_without_agg(bool value) { sift_planning_without_sift_agg = value; }
void sift_ap_set_explain_refusals(bool value) { sift_explain_refusals = value; }
void sift_ap_set_hashjoin(bool value) { enable_hashjoin = value; }
void sift_ap_count_specs(void) { SIFT_PLAN_COUNT(specs); }
void sift_ap_count_legs(void) { SIFT_PLAN_COUNT(legs); }

SiftStatus
sift_ap_parent_members(const EquivalenceClass *ec, uint64 *out, SiftErrBuf *err)
{
#if PG_VERSION_NUM < 180000
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
 {
  *out = SIFT_U64_PTR(sift_ec_parent_members(ec));
 }
	SIFT_HOST_CATCH();
	return st;
#else
	*out = SIFT_U64_PTR(ec->ec_members);
	return SIFT_STATUS_OK;
#endif
}

uint64
sift_ap_rel_flags(const RelOptInfo *p)
{
	return ((uint64) IS_DUMMY_REL((RelOptInfo *) p) | ((uint64) IS_SIMPLE_REL((const RelOptInfo *) p) << 1));
}

uint64
sift_ap_row_kind(const RowCompareExpr *p)
{
	return ROWCMP_KIND(p);
}

uint64
sift_ap_float_value(Float *p)
{
	return ap_f64_u64(floatVal(p));
}

uint64
sift_ap_disabled(const Path *p)
{
	return sift_path_disabled(p);
}

uint64
sift_ap_descending(const PathKey *p)
{
	return sift_pathkey_descending(p);
}

uint64
sift_ap_scan_flags(const CustomScan *p)
{
	return ((uint64) sift_is_agg_scan((const CustomScan *) p) | ((uint64) sift_is_agg_scan_excl_join_filter((const CustomScan *) p) << 1) | ((uint64) sift_has_agg_spec((const CustomScan *) p) << 2) | ((uint64) sift_is_scope_scan((const CustomScan *) p) << 3) | ((uint64) sift_is_agg_family_scan((const CustomScan *) p) << 4));
}

uint64
sift_ap_part_count(const RelOptInfo *p)
{
	return p->part_scheme ? p->part_scheme->partnatts : 0;
}

ApPartKey
sift_ap_part_key(const RelOptInfo *p, int64 idx)
{
	return (ApPartKey) {SIFT_U64_PTR(p->partexprs[idx]), p->part_scheme->partopfamily[idx], p->part_scheme->partcollation[idx]};
}

ApIndexRelation
sift_ap_index_metadata(const RelationData *rel)
{
	Form_pg_index ix = rel->rd_index;
	ApIndexRelation info = {.oid = RelationGetRelid(rel), .am = rel->rd_rel->relam};

	if (ix != NULL)
	{
		info.has_index = true;
		info.index_relid = ix->indrelid;
		if (ix->indnatts > 0)
		{
			info.first_key = ix->indkey.values[0];
			info.valid_lead = ix->indisvalid && info.am < FirstNormalObjectId;
		}
	}
	return info;
}

ApRelation
sift_ap_relation_info(const RelationData *p)
{
	TupleDesc td = RelationGetDescr(p);
	return (ApRelation) {td->natts, td->constr && td->constr->has_generated_stored, SIFT_U64_PTR(p->rd_options), p->rd_options ? VARSIZE_ANY(p->rd_options) : 0, RelationGetRelid(p)};
}

ApStoreFeatures
sift_ap_features(const SiftStoreOps *p)
{
	const SiftStoreOps *ops = p;
	const SiftZoneOps *z = ops ? ops->zone : NULL;
		const SiftOrderOps *o = ops ? ops->order : NULL;
		const SiftJsonbOps *j = ops ? ops->jsonb : NULL;
		const SiftScopeOps *sc = ops ? ops->scope : NULL;

		return (ApStoreFeatures) {
			z ? ((uint64) z->table_text | ((uint64) z->table_star << 1) | ((uint64) z->table_json << 2) | ((uint64) (uint32) z->batch_cols << 32)) : 0,
			o ? ((uint64) o->rows_serves | ((uint64) (o->scan_rows != NULL) << 8) | ((uint64) (o->walk_rows != NULL) << 9) | ((uint64) (o->lead_att != NULL) << 10)) : 0,
			j ? ((uint64) j->exact_values | ((uint64) j->doc_presence << 1) | ((uint64) j->int_casts << 2) | ((uint64) j->unnest_raise_rows << 3) | ((uint64) (j->unnest_par != NULL) << 4) | ((uint64) j->unnest_keys << 5) | ((uint64) j->array_length << 6) | ((uint64) (j->paths_exact != NULL) << 7) | ((uint64) (j->path_declared != NULL) << 8) | ((uint64) j->table_elems << 9) | ((uint64) j->row_quals << 10) | ((uint64) j->streams << 11) | ((uint64) j->where_flags << 12) | ((uint64) (j->float8_paths_bounded != NULL) << 13) | ((uint64) (j->key_leaf != NULL) << 14)) : 0,
			(ops && ops->par != NULL ? 1ULL : 0ULL) | (sc && sc->topk_paths ? 2ULL : 0ULL) | (ops && ops->cached_open != NULL ? 4ULL : 0ULL) | (sc != NULL ? 8ULL : 0ULL)
		};
}

ApInterval
sift_ap_interval(const Const *p)
{
	const Interval *iv = DatumGetIntervalP(p->constvalue);
	return (ApInterval) {INTERVAL_NOT_FINITE(iv), (uint64) (int64) iv->month, (uint64) (int64) iv->day, (uint64) iv->time};
}

uint64
sift_ap_source(const SiftAggRelSource *p, int64 idx)
{
	return SIFT_U64_PTR(&p[idx]);
}

uint64
sift_ap_tid(const Const *p)
{
	const Const *c = p;
	return !c->constisnull && c->consttype == TIDOID ? (((uint64) ItemPointerGetBlockNumberNoCheck(DatumGetItemPointer(c->constvalue)) << 16) | ItemPointerGetOffsetNumberNoCheck(DatumGetItemPointer(c->constvalue))) : 0;
}

uint64
sift_ap_group_path(const CustomPath *p)
{
	return p->methods == sift_agg_group_methods();
}

uint64
sift_ap_agg_path(const CustomPath *p)
{
	const CustomPathMethods *m = p->methods;
	return (m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods || m == &sift_agg_first_path_methods || m == &sift_agg_batch_agg_path_methods || m == &sift_agg_join_path_methods || m == &sift_agg_push_path_methods || m == &sift_agg_scope_path_methods || m == &sift_agg_sip_path_methods || m == &sift_agg_col_scan_path_methods || m == &sift_agg_stream_path_methods || m == &sift_agg_topn_path_methods || m == &sift_agg_two_path_methods || m == &sift_agg_window_path_methods);
}

uint64
sift_ap_method_flags(const CustomScan *p)
{
	const CustomScanMethods *m = p->methods;
			bool		sc = m == &sift_agg_scope_scan_methods;

			for (int i = 0; !sc && i < sift_store_ops_count(); i++)
				sc = sift_store_ops_at(i)->scope && m == sift_store_ops_at(i)->scope->exec;
			bool		a2 = m == &sift_agg_plan_methods || m == &sift_agg_ordered_plan_methods;
			bool		a3 = a2 || m == &sift_agg_asof_plan_methods || m == &sift_agg_first_plan_methods || m == &sift_agg_batch_agg_plan_methods || m == &sift_agg_join_plan_methods || m == &sift_agg_push_plan_methods || m == &sift_agg_stream_plan_methods || m == &sift_agg_topn_plan_methods || m == &sift_agg_two_plan_methods || m == &sift_agg_window_plan_methods || sc;
			bool		a4 = m == &sift_agg_sip_plan_methods || m == &sift_agg_col_scan_plan_methods || a3;

			return ((uint64) sc << 1) | ((uint64) a2 << 2) | ((uint64) a3 << 3) | ((uint64) a4 << 4) | ((uint64) (m == &sift_hybrid_agg_plan_methods || a4) << 5) | ((uint64) (m == &sift_agg_rank_plan_methods) << 7);
}

uint64
sift_ap_scan_order(const CustomScan *p)
{
	const CustomScanMethods *m = p->methods;
	return (m == &sift_agg_plan_methods || m == &sift_agg_stream_plan_methods) ? 1 : (m == &sift_agg_ordered_plan_methods || m == &sift_agg_topn_plan_methods) ? 2 : m == &sift_agg_two_plan_methods ? 3 : 0;
}

uint64 sift_ap_struct_size(uint64 id) { return id < lengthof(ap_sizes) ? ap_sizes[id] : 0; }


static int
ap_path_cost_cmp(const ListCell *a, const ListCell *b)
{
	return compare_path_costs((Path *) lfirst(a), (Path *) lfirst(b), TOTAL_COST);
}

static bool
ap_collect_child_cb(Node *n, List **out)
{
	if (n != NULL)
		*out = lappend(*out, n);
	return false;
}

static Node *
ap_collect_mut_cb(Node *n, List **out)
{
	*out = lappend(*out, n);
	return n;
}

static bool
ap_walk_buf_cb(Node *n, ApTreeBuf *m)
{
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return false;
}

static Node *
ap_mut_buf_cb(Node *n, ApTreeBuf *m)
{
	if (m->apply)
		return m->n < m->cap ? (Node *) (uintptr_t) m->buf[m->n++] : n;
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return n;
}

static Node *
ap_cb_mut(Node *n, ApCbCtx *mc)
{
	return mc->st != SIFT_STATUS_OK ? n
		: (Node *) ((void *(*) (void *, void *, SiftStatus *, SiftErrBuf *)) mc->cb)(n, mc->ctx, &mc->st, mc->err);
}

static bool
ap_cb_walk(Node *n, ApCbCtx *wc)
{
	return wc->st != SIFT_STATUS_OK ? true
		: ((bool (*) (void *, void *, SiftStatus *, SiftErrBuf *)) wc->cb)(n, wc->ctx, &wc->st, wc->err);
}

static bool
ap_leader_only_fn(Oid fid, void *ctx pg_attribute_unused())
{
	return func_parallel(fid) != PROPARALLEL_SAFE;
}

static void *
ap_make_or_copy(uint32 k, const void *src)
{
	static const Size sz[] = {
		0, sizeof(Query), sizeof(RangeTblEntry), sizeof(RangeTblRef), sizeof(FromExpr), sizeof(JoinExpr),
		sizeof(CommonTableExpr), sizeof(SortGroupClause), sizeof(Param), sizeof(NullTest), sizeof(BooleanTest),
		sizeof(CaseExpr), sizeof(CaseWhen), sizeof(CoalesceExpr), sizeof(BoolExpr), sizeof(RowCompareExpr),
		sizeof(JsonExpr), sizeof(JsonBehavior), sizeof(ScalarArrayOpExpr), sizeof(SubLink), sizeof(Aggref),
		sizeof(CustomPath), sizeof(CustomScan), sizeof(WindowAggPath), sizeof(SubqueryScanPath),
		sizeof(IndexOptInfo), sizeof(RelOptInfo), sizeof(AggPath), sizeof(GroupPath), sizeof(GroupingSetsPath),
		sizeof(ProjectionPath), sizeof(PathTarget), sizeof(SetOperationStmt), sizeof(CaseTestExpr),
		sizeof(CoerceViaIO), sizeof(PlannerInfo), sizeof(RelabelType), sizeof(RestrictInfo), sizeof(GroupingFunc), sizeof(PlannerGlobal), sizeof(JoinDomain), sizeof(AggState)
	};
	static const NodeTag tg[] = {
		0, T_Query, T_RangeTblEntry, T_RangeTblRef, T_FromExpr, T_JoinExpr,
		T_CommonTableExpr, T_SortGroupClause, T_Param, T_NullTest, T_BooleanTest,
		T_CaseExpr, T_CaseWhen, T_CoalesceExpr, T_BoolExpr, T_RowCompareExpr,
		T_JsonExpr, T_JsonBehavior, T_ScalarArrayOpExpr, T_SubLink, T_Aggref,
		T_CustomPath, T_CustomScan, T_WindowAggPath, T_SubqueryScanPath,
		T_IndexOptInfo, T_RelOptInfo, T_AggPath, T_GroupPath, T_GroupingSetsPath,
		T_ProjectionPath, T_PathTarget, T_SetOperationStmt, T_CaseTestExpr,
		T_CoerceViaIO, T_PlannerInfo, T_RelabelType, T_RestrictInfo, T_GroupingFunc, T_PlannerGlobal, T_JoinDomain, T_AggState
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

AP_PG_CALL(sift_ap_make_or_copy, (uint64 kind, const void *src, void **out, SiftErrBuf *err), *out = ap_make_or_copy((uint32) kind, src))
AP_PG_CALL(sift_ap_append, (List *list, void *item, List **out, SiftErrBuf *err), *out = lappend(list,item))
AP_PG_CALL(sift_ap_append_int, (List *list, int64 index, List **out, SiftErrBuf *err), *out = lappend_int(list,(int)index))
AP_PG_CALL(sift_ap_append_oid, (List *list, uint64 oid, List **out, SiftErrBuf *err), *out = lappend_oid(list,(Oid)oid))
AP_PG_CALL(sift_ap_prepend, (List *list, void *item, List **out, SiftErrBuf *err), *out = lcons(item,list))
AP_PG_CALL(sift_ap_list1, (void *a, List **out, SiftErrBuf *err), *out = list_make1(a))
AP_PG_CALL(sift_ap_list2, (void *a, void *b, List **out, SiftErrBuf *err), *out = list_make2(a,b))
AP_PG_CALL(sift_ap_list3, (void *a, void *b, void *c, List **out, SiftErrBuf *err), *out = list_make3(a,b,c))
AP_PG_CALL(sift_ap_list4, (void *a, void *b, void *c, void *d, List **out, SiftErrBuf *err), *out = list_make4(a,b,c,d))
AP_PG_CALL(sift_ap_list5, (void *a, void *b, void *c, void *d, void *e, List **out, SiftErrBuf *err), *out = list_make5(a,b,c,d,e))
AP_PG_CALL(sift_ap_int_list, (int64 index, List **out, SiftErrBuf *err), *out = list_make1_int((int)index))
AP_PG_CALL(sift_ap_oid_list, (uint64 oid, List **out, SiftErrBuf *err), *out = list_make1_oid((Oid)oid))
AP_PG_CALL(sift_ap_copy_list, (List *list, List **out, SiftErrBuf *err), *out = list_copy(list))
AP_PG_CALL(sift_ap_copy_head, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_copy_head(list,(int)index))
AP_PG_CALL(sift_ap_copy_tail, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_copy_tail(list,(int)index))
AP_PG_CALL(sift_ap_concat, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat(list,other))
AP_PG_CALL(sift_ap_concat_copy, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat_copy(list,other))
AP_PG_CALL(sift_ap_concat_unique, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat_unique_ptr(list,other))
AP_PG_CALL(sift_ap_unique_ptr, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_append_unique_ptr(list,item))
AP_PG_CALL(sift_ap_unique_oid, (List *list, uint64 oid, List **out, SiftErrBuf *err), *out = list_append_unique_oid(list,(Oid)oid))
AP_PG_CALL(sift_ap_insert, (List *list, int64 index, void *item, List **out, SiftErrBuf *err), *out = list_insert_nth(list,(int)index,item))
AP_PG_CALL(sift_ap_delete_ptr, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_delete_ptr(list,item))
AP_PG_CALL(sift_ap_delete_last, (List *list, List **out, SiftErrBuf *err), *out = list_delete_last(list))
AP_PG_CALL(sift_ap_difference, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_difference_ptr(list,other))
AP_PG_CALL(sift_ap_truncate, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_truncate(list,(int)index))
AP_PG_CALL(sift_ap_free_list, (List *list, List **out, SiftErrBuf *err), *out = (list_free(list), list))
AP_PG_CALL(sift_ap_free_deep, (List *list, List **out, SiftErrBuf *err), *out = (list_free_deep(list), list))
AP_PG_CALL(sift_ap_list_member, (List *list, void *item, uint64 *out, SiftErrBuf *err), *out = list_member(list,item))
AP_PG_CALL(sift_ap_sort_paths, (List *list, List **out, SiftErrBuf *err), *out = (list_sort(list,ap_path_cost_cmp), list))
AP_PG_CALL(sift_ap_append_unique, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_append_unique(list,item))
AP_PG_CALL(sift_ap_bms_singleton, (int64 member, Bitmapset **out, SiftErrBuf *err), *out = bms_make_singleton((int)member))
AP_PG_CALL(sift_ap_bms_add_member, (Bitmapset *set, int64 member, Bitmapset **out, SiftErrBuf *err), *out = bms_add_member(set,(int)member))
AP_PG_CALL(sift_ap_bms_del_member, (Bitmapset *set, int64 member, Bitmapset **out, SiftErrBuf *err), *out = bms_del_member(set,(int)member))
AP_PG_CALL(sift_ap_bms_add_range, (Bitmapset *set, int64 member, int64 last, Bitmapset **out, SiftErrBuf *err), *out = bms_add_range(set,(int)member,(int)last))
AP_PG_CALL(sift_ap_bms_union, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_union(set,other))
AP_PG_CALL(sift_ap_bms_add_members, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_add_members(set,other))
AP_PG_CALL(sift_ap_bms_intersect, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_intersect(set,other))
AP_PG_CALL(sift_ap_bms_difference, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_difference(set,other))
AP_PG_CALL(sift_ap_bms_del_members, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_del_members(set,other))
AP_PG_CALL(sift_ap_bms_copy, (Bitmapset *set, Bitmapset **out, SiftErrBuf *err), *out = bms_copy(set))
AP_PG_CALL(sift_ap_bms_free, (Bitmapset *set, Bitmapset **out, SiftErrBuf *err), *out = (bms_free(set), set))
AP_PG_CALL(sift_ap_make_bitmap, (const uint64 *values, uint64 count, Bitmapset **out, SiftErrBuf *err), *out = NULL; for (uint64 k=0;k<count;k++) *out = bms_add_member(*out,(int)values[k]))
AP_PG_CALL(sift_ap_make_list, (const uint64 *values, uint64 count, List **out, SiftErrBuf *err), *out = NIL; for (uint64 k=0;k<count;k++) *out = lappend(*out,(void *)(uintptr_t)values[k]))
AP_PG_CALL(sift_ap_make_ints, (const uint64 *values, uint64 count, List **out, SiftErrBuf *err), *out = NIL; for (uint64 k=0;k<count;k++) *out = lappend_int(*out,(int)values[k]))
AP_PG_CALL(sift_ap_alloc, (uint64 bytes, void **out, SiftErrBuf *err), *out = palloc(bytes))
AP_PG_CALL(sift_ap_alloc_zero, (uint64 bytes, void **out, SiftErrBuf *err), *out = palloc0(bytes))
AP_PG_CALL(sift_ap_resize, (void *value, uint64 bytes, void **out, SiftErrBuf *err), *out = repalloc(value,bytes))
AP_PG_CALL(sift_ap_free, (void *value, void **out, SiftErrBuf *err), *out = (pfree(value),value))
AP_PG_CALL(sift_ap_duplicate, (const char *value, void **out, SiftErrBuf *err), *out = pstrdup(value))
AP_PG_CALL(sift_ap_duplicate_n, (const char *value, uint64 bytes, void **out, SiftErrBuf *err), *out = pnstrdup(value,bytes))
MemoryContext sift_ap_switch(MemoryContext context) { return MemoryContextSwitchTo(context); }
AP_PG_CALL(sift_ap_context_alloc, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAlloc(cx,bytes))
AP_PG_CALL(sift_ap_context_zero, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAllocZero(cx,bytes))
AP_PG_CALL(sift_ap_aligned, (MemoryContext context, uint64 bytes, uint64 align, int64 flags, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAllocAligned(cx,bytes,align,(int)flags))
AP_PG_CALL(sift_ap_delete_context, (MemoryContext context, void **out, SiftErrBuf *err), *out = (MemoryContextDelete(context),context))
AP_PG_CALL(sift_ap_reset_context, (MemoryContext context, void **out, SiftErrBuf *err), *out = (MemoryContextReset(context),context))
AP_PG_CALL(sift_ap_create_context, (MemoryContext context, const char *label, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_mem_allocset_create(cx,label))
AP_PG_CALL(sift_ap_own, (MemoryContext context, void *value, void *dropper, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_rs_own(cx,value,(void (*)(void *))dropper))
AP_PG_CALL(sift_ap_drop_owned, (SiftRsOwned *owned, void **out, SiftErrBuf *err), *out = (sift_rs_owned_drop(owned),owned))
AP_PG_CALL(sift_ap_on_reset, (MemoryContext context, void *callback, void *arg, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; MemoryContextCallback *cb=MemoryContextAllocZero(cx,sizeof(*cb)); cb->func=(MemoryContextCallbackFunction)callback; cb->arg=arg ? arg : cx; MemoryContextRegisterResetCallback(cx,cb); *out = context)
AP_PG_CALL(sift_ap_huge_zero, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAllocExtended(cx,bytes,MCXT_ALLOC_HUGE|MCXT_ALLOC_ZERO))
AP_PG_CALL(sift_ap_allocated, (MemoryContext context, uint64 recurse, uint64 *out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextMemAllocated(cx,recurse!=0))
AP_PG_CALL(sift_ap_small_context, (MemoryContext context, const char *label, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = AllocSetContextCreateInternal(cx,label,ALLOCSET_SMALL_SIZES))
void *sift_ap_chunk_context(void *p) { return GetMemoryChunkContext(p); }


AP_PG_CALL(sift_ap_ast_equal, (Node *n, void *other, uint64 *out, SiftErrBuf *err), *out = (uint64) equal(n, other))
uint64
sift_ap_ast_is_and(Node *n)
{
	return (uint64) is_andclause(n);
}
uint64
sift_ap_ast_is_or(Node *n)
{
	return (uint64) is_orclause(n);
}
uint64
sift_ap_ast_is_not(Node *n)
{
	return (uint64) is_notclause(n);
}
AP_PG_CALL(sift_ap_ast_has_vars, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_var_clause(n))
AP_PG_CALL(sift_ap_ast_vars_at_level, (Node *n, int64 index, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_vars_of_level(n, (int) index))
AP_PG_CALL(sift_ap_ast_volatile, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_volatile_functions(n))
AP_PG_CALL(sift_ap_ast_mutable, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_mutable_functions(n))
AP_PG_CALL(sift_ap_ast_subplans, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_subplans(n))
AP_PG_CALL(sift_ap_ast_agg, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_agg_clause(n))
AP_PG_CALL(sift_ap_ast_aggs_at_level, (Node *n, int64 index, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_aggs_of_level(n, (int) index))
AP_PG_CALL(sift_ap_ast_window, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_window_function(n))
AP_PG_CALL(sift_ap_ast_sublink, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) checkExprHasSubLink(n))
AP_PG_CALL(sift_ap_ast_returns_set, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) expression_returns_set(n))
AP_PG_CALL(sift_ap_ast_leaked_vars, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) contain_leaked_vars(n))
uint64
sift_ap_ast_const_list(Node *n)
{
	return (uint64) sift_const_list(n);
}
AP_PG_CALL(sift_ap_ast_implied, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_implied_by((List *) n, (List *) other, first != 0))
AP_PG_CALL(sift_ap_ast_refuted, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_refuted_by((List *) n, (List *) other, first != 0))
AP_PG_CALL(sift_ap_ast_leader_only, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) check_functions_in_node(n, ap_leader_only_fn, NULL))
AP_PG_CALL(sift_ap_ast_copy, (Node *n, void **out, SiftErrBuf *err), *out = copyObject(n))
AP_PG_CALL(sift_ap_ast_negate, (Node *n, void **out, SiftErrBuf *err), *out = (void *) negate_clause(n))
AP_PG_CALL(sift_ap_ast_eval_const, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) eval_const_expressions((PlannerInfo *) other, n))
AP_PG_CALL(sift_ap_ast_ands_implicit, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_ands_implicit((Expr *) n))
AP_PG_CALL(sift_ap_ast_ands_explicit, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_ands_explicit((List *) n))
AP_PG_CALL(sift_ap_ast_make_and, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_andclause((List *) n))
AP_PG_CALL(sift_ap_ast_make_or, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_orclause((List *) n))
AP_PG_CALL(sift_ap_ast_make_not, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_notclause((Expr *) n))
AP_PG_CALL(sift_ap_ast_change_vars, (Node *n, uint64 first, uint64 second, int64 index, SiftErrBuf *err), ChangeVarNodes(n, (Index) first, (Index) second, (int) index))
AP_PG_CALL(sift_ap_ast_increment_levels, (Node *n, int64 index, int64 level, SiftErrBuf *err), IncrementVarSublevelsUp(n, (int) index, (int) level))
AP_PG_CALL(sift_ap_ast_offset_vars, (Node *n, int64 index, int64 level, SiftErrBuf *err), OffsetVarNodes(n, (int) index, (int) level))
AP_PG_CALL(sift_ap_ast_fix_ops, (Node *n, SiftErrBuf *err), fix_opfuncids(n))
AP_PG_CALL(sift_ap_ast_set_op, (Node *n, SiftErrBuf *err), set_opfuncid((OpExpr *) n))
AP_PG_CALL(sift_ap_ast_check_stack, (SiftErrBuf *err), CHECK_FOR_INTERRUPTS(); check_stack_depth())
AP_PG_CALL(sift_ap_ast_varattnos, (Node *n, uint64 first, void **out, SiftErrBuf *err), Bitmapset *vars = NULL; pull_varattnos(n, (Index) first, &vars); *out = vars)
AP_PG_CALL(sift_ap_ast_combine_tables, (Query *query, const Query *source, SiftErrBuf *err), CombineRangeTables(&query->rtable, &query->rteperminfos, source->rtable, source->rteperminfos))
AP_PG_CALL(sift_ap_ast_map_attnos, (Node *n, void *other, uint64 first, int64 index, int64 level, void **out, SiftErrBuf *err), bool whole_row = false; *out = map_variable_attnos(n, (int) index, (int) level, (const AttrMap *) other, (Oid) first, &whole_row))
AP_PG_CALL(sift_ap_ast_expand_rte, (Node *n, int64 index, ApExpandedRte *out, SiftErrBuf *err), sift_expand_rte_dropped((RangeTblEntry *) n, (int) index, &out->names, &out->columns))
AP_PG_CALL(sift_ap_ast_and_qual, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) make_and_qual(n, (Node *) other))
void *
sift_ap_ast_not_arg(Node *n)
{
	return (void *) get_notclausearg((Expr *) n);
}
AP_PG_CALL(sift_ap_ast_strip_coercions, (Node *n, void **out, SiftErrBuf *err), *out = (void *) strip_implicit_coercions(n))
void *
sift_ap_ast_strip_relabel(Node *n)
{
	return (void *) sift_strip_relabel(n);
}
AP_PG_CALL(sift_ap_ast_func_args, (Node *n, void **out, SiftErrBuf *err), *out = (void *) func_args(n))
AP_PG_CALL(sift_ap_ast_varnos, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) pull_varnos((PlannerInfo *) other, n))
AP_PG_CALL(sift_ap_ast_varnos_at_level, (Node *n, void *other, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_varnos_of_level((PlannerInfo *) other, n, (int) index))
AP_PG_CALL(sift_ap_ast_var_clause, (Node *n, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_var_clause(n, (int) index))
AP_PG_CALL(sift_ap_ast_vars_of_level, (Node *n, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_vars_of_level(n, (int) index))
AP_PG_CALL(sift_ap_ast_nonnullable, (Node *n, void **out, SiftErrBuf *err), *out = (void *) find_nonnullable_vars(n))
AP_PG_CALL(sift_ap_ast_jointree_relids, (Node *n, uint64 first, uint64 second, void **out, SiftErrBuf *err), *out = (void *) get_relids_in_jointree(n, first != 0, second != 0))
AP_PG_CALL(sift_ap_ast_add_nulling, (Node *n, void *other, void *parent, void **out, SiftErrBuf *err), *out = (void *) add_nulling_relids(n, (Relids) other, (Relids) parent))
void *
sift_ap_ast_tle_by_resno(Node *n, int64 index)
{
	return (void *) get_tle_by_resno((List *) n, (AttrNumber) index);
}
AP_PG_CALL(sift_ap_ast_permissions, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) getRTEPermissionInfo((List *) n, (RangeTblEntry *) other))
AP_PG_CALL(sift_ap_ast_attrmap, (int64 index, void **out, SiftErrBuf *err), *out = (void *) make_attrmap((int) index))
AP_PG_CALL(sift_ap_ast_coerce, (Node *n, uint64 first, uint64 second, int64 index, uint64 explicit_cast, void **out, SiftErrBuf *err), *out = (void *) coerce_to_target_type(NULL, n, (Oid) first, (Oid) second, (int32) index, explicit_cast != 0 ? COERCION_EXPLICIT : COERCION_IMPLICIT, COERCE_IMPLICIT_CAST, -1))
AP_PG_CALL(sift_ap_ast_actual_clauses, (Node *n, uint64 first, void **out, SiftErrBuf *err), *out = (void *) extract_actual_clauses((List *) n, first != 0))
AP_PG_CALL(sift_ap_ast_adjust_appendrel, (Node *n, void *other, void *parent, void *child, void **out, SiftErrBuf *err), *out = (void *) adjust_appendrel_attrs_multilevel((PlannerInfo *) other, n, (RelOptInfo *) parent, (RelOptInfo *) child))

/* `pl_cte_tree::WalkCtrl`: what the Rust visitor of a deep walk answers per node. */
enum { AP_WALK_RECURSE, AP_WALK_SKIP, AP_WALK_STOP };
typedef struct ApDeepWalk
{
	uint32		(*visit) (Node *, void *);
	void	   *ctx;
	bool		skip_const_list;
} ApDeepWalk;

static bool ap_deep_walk_cb(Node *n, ApDeepWalk *w) {
	uint32		ctrl;
	if (n == NULL || (w->skip_const_list && sift_const_list(n)))
		return false;
	CHECK_FOR_INTERRUPTS();
	ctrl = w->visit(n, w->ctx);
	return ctrl == AP_WALK_RECURSE ? expression_tree_walker(n, ap_deep_walk_cb, w) : ctrl == AP_WALK_STOP;
}

AP_PG_CALL(sift_ap_walk_expr_buffer, (Node *node, uint64 *buffer, size_t capacity, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, false};
	expression_tree_walker(node, ap_walk_buf_cb, &tb); *out = tb.n)
AP_PG_CALL(sift_ap_mutate_expr_buffer, (Node *node, uint64 *buffer, size_t capacity, bool apply, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	Node *result = (Node *) expression_tree_mutator(node, ap_mut_buf_cb, &tb);
	if (!apply && !IsA(node, List) && result != node && result != NULL) pfree(result);
	*out = apply ? SIFT_U64_PTR(result) : tb.n)
AP_PG_CALL(sift_ap_walk_expr_children, (Node *node, List **out, SiftErrBuf *err),
	List *kids = NIL; expression_tree_walker(node, ap_collect_child_cb, &kids); *out = kids)
AP_PG_CALL(sift_ap_walk_expr, (Node *node, void *callback, void *context, uint64 *out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = expression_tree_walker(node, ap_cb_walk, &cb); st = cb.st)
AP_PG_CALL(sift_ap_mutate_expr_children, (Node *node, List **out, SiftErrBuf *err),
	List *kids = NIL; expression_tree_mutator(node, ap_collect_mut_cb, &kids); *out = kids)
AP_PG_CALL(sift_ap_mutate_expr, (Node *node, void *callback, void *context, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = (Node *) expression_tree_mutator(node, ap_cb_mut, &cb); st = cb.st)
AP_PG_CALL(sift_ap_deep_expr, (Node *node, void *callback, void *context, bool skip, uint64 *out, SiftErrBuf *err),
	ApDeepWalk w = {(uint32 (*) (Node *, void *)) callback, context, skip};
	*out = ap_deep_walk_cb(node, &w))
AP_PG_CALL(sift_ap_raw_walk_expr, (Node *node, void *callback, void *context, uint64 *out, SiftErrBuf *err),
	*out = expression_tree_walker(node, (bool (*) (Node *, void *)) callback, context))
AP_PG_CALL(sift_ap_walk_query_buffer, (Query *node, uint64 *buffer, size_t capacity, int flags, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, false};
	query_tree_walker(node, ap_walk_buf_cb, &tb, flags); *out = tb.n)
AP_PG_CALL(sift_ap_mutate_query_buffer, (Query *node, uint64 *buffer, size_t capacity, bool apply, int flags, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	Node *result = (Node *) query_tree_mutator(node, ap_mut_buf_cb, &tb, flags);
	*out = apply ? SIFT_U64_PTR(result) : tb.n)
AP_PG_CALL(sift_ap_walk_query_children, (Query *node, int flags, List **out, SiftErrBuf *err),
	List *kids = NIL; query_tree_walker(node, ap_collect_child_cb, &kids, flags); *out = kids)
AP_PG_CALL(sift_ap_walk_query, (Query *node, void *callback, void *context, int flags, uint64 *out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = query_tree_walker(node, ap_cb_walk, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_mutate_query_children, (Query *node, int flags, List **out, SiftErrBuf *err),
	List *kids = NIL; query_tree_mutator(node, ap_collect_mut_cb, &kids, flags & ~QTW_DONT_COPY_QUERY); *out = kids)
AP_PG_CALL(sift_ap_mutate_query, (Query *node, void *callback, void *context, int flags, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = (Node *) query_tree_mutator(node, ap_cb_mut, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_deep_query, (Query *node, void *callback, void *context, bool skip, int flags, uint64 *out, SiftErrBuf *err),
	ApDeepWalk w = {(uint32 (*) (Node *, void *)) callback, context, skip};
	*out = query_tree_walker(node, ap_deep_walk_cb, &w, flags))
AP_PG_CALL(sift_ap_raw_walk_query, (Query *node, void *callback, void *context, uint64 *out, SiftErrBuf *err),
	*out = query_tree_walker(node, (bool (*) (Node *, void *)) callback, context, 0))
AP_PG_CALL(sift_ap_walk_rte_children, (RangeTblEntry *node, int flags, List **out, SiftErrBuf *err),
	List *kids = NIL; range_table_entry_walker(node, ap_collect_child_cb, &kids, flags); *out = kids)
AP_PG_CALL(sift_ap_short_mutate, (Node *node, void *callback, void *context, PlannerInfo *root, int *count, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = sift_agg_short_mutator(node, (Node *(*) (Node *, void *)) ap_cb_mut, &cb, root, count); st = cb.st)
AP_PG_CALL(sift_ap_raw_mutate_expr, (Node *node, void *callback, void *context, Node **out, SiftErrBuf *err),
	*out = expression_tree_mutator(node, (Node *(*) (Node *, void *)) callback, context))

AP_PG_CALL(sift_ap_make_var, (uint64 varno, int64 attno, uint64 type, int64 typmod, uint64 coll, uint64 level, void **out, SiftErrBuf *err),
	*out = (void *) makeVar((Index) varno, (AttrNumber) attno, (Oid) type, (int32) typmod, (Oid) coll, (Index) level))
AP_PG_CALL(sift_ap_make_const, (uint64 type, int64 typmod, uint64 coll, int64 length, uint64 value, uint64 is_null, uint64 byval, void **out, SiftErrBuf *err),
	*out = (void *) makeConst((Oid) type, (int32) typmod, (Oid) coll, (int) length, (Datum) value, is_null != 0, byval != 0))
AP_PG_CALL(sift_ap_make_op, (uint64 op, uint64 type, uint64 returns_set, void *left, void *right, uint64 coll, uint64 input_coll, int64 resolve, void **out, SiftErrBuf *err),
	OpExpr *oe = (OpExpr *) make_opclause((Oid) op, (Oid) type, returns_set != 0, (Expr *) left, (Expr *) right, (Oid) coll, (Oid) input_coll); if (resolve != 0) set_opfuncid(oe); *out = oe)
AP_PG_CALL(sift_ap_make_func, (uint64 fn, uint64 type, void *args, uint64 coll, uint64 input_coll, int64 form, void **out, SiftErrBuf *err),
	*out = (void *) makeFuncExpr((Oid) fn, (Oid) type, (List *) args, (Oid) coll, (Oid) input_coll, (CoercionForm) form))
AP_PG_CALL(sift_ap_bool_const, (uint64 value, uint64 is_null, void **out, SiftErrBuf *err),
	*out = (void *) makeBoolConst(value != 0, is_null != 0))
AP_PG_CALL(sift_ap_null_const, (uint64 type, int64 typmod, uint64 coll, void **out, SiftErrBuf *err),
	*out = (void *) makeNullConst((Oid) type, (int32) typmod, (Oid) coll))
AP_PG_CALL(sift_ap_bool_expr, (int64 kind, void *args, int64 location, void **out, SiftErrBuf *err),
	*out = (void *) makeBoolExpr((BoolExprType) kind, (List *) args, (int) location))
AP_PG_CALL(sift_ap_target_entry, (void *expr, int64 resno, void *name, uint64 duplicate, int64 junk, void **out, SiftErrBuf *err),
	*out = (void *) makeTargetEntry((Expr *) expr, (AttrNumber) resno, name != NULL ? (duplicate != 0 ? pstrdup((const char *) name) : (char *) name) : NULL, junk != 0))
AP_PG_CALL(sift_ap_var_from_entry, (uint64 varno, void *entry, void **out, SiftErrBuf *err),
	*out = (void *) makeVarFromTargetEntry((Index) varno, (TargetEntry *) entry))
AP_PG_CALL(sift_ap_relabel, (void *expr, uint64 type, int64 typmod, uint64 coll, int64 form, void **out, SiftErrBuf *err),
	*out = (void *) makeRelabelType((Expr *) expr, (Oid) type, (int32) typmod, (Oid) coll, (CoercionForm) form))
AP_PG_CALL(sift_ap_from_expr, (void *from_list, void *quals, void **out, SiftErrBuf *err),
	*out = (void *) makeFromExpr((List *) from_list, (Node *) quals))
AP_PG_CALL(sift_ap_make_string, (void *value, uint64 duplicate, void **out, SiftErrBuf *err),
	*out = (void *) makeString(duplicate != 0 ? pstrdup((const char *) value) : (char *) value))
AP_PG_CALL(sift_ap_make_integer, (int64 value, void **out, SiftErrBuf *err),
	*out = (void *) makeInteger((int) value))
AP_PG_CALL(sift_ap_make_alias, (void *name, uint64 duplicate, void *columns, void **out, SiftErrBuf *err),
	*out = (void *) makeAlias(duplicate != 0 ? pstrdup((const char *) name) : (char *) name, (List *) columns))
AP_PG_CALL(sift_ap_grouping_set, (int64 kind, void *content, int64 location, void **out, SiftErrBuf *err),
	*out = (void *) makeGroupingSet((GroupingSetKind) kind, (List *) content, (int) location))
AP_PG_CALL(sift_ap_copy_entry, (void *entry, void **out, SiftErrBuf *err),
	*out = (void *) flatCopyTargetEntry((TargetEntry *) entry))

static char *
ap_fmt_one(const char *fmt, const char *sarg, int iarg, bool is_str)
{
	StringInfoData buf;
	const char *p = strstr(fmt, is_str ? "%s" : "%d");

	initStringInfo(&buf);
	if (p == NULL)
	{
		appendStringInfoString(&buf, fmt);
		return buf.data;
	}
	appendBinaryStringInfo(&buf, fmt, (int) (p - fmt));
	if (is_str)
		appendStringInfoString(&buf, sarg ? sarg : "");
	else
		appendStringInfo(&buf, "%d", iarg);
	appendStringInfoString(&buf, p + 2);
	return buf.data;
}

AP_PG_CALL(sift_ap_quote_name, (const char *name, char **out, SiftErrBuf *err), *out = (char *) quote_identifier(name))
AP_PG_CALL(sift_ap_format_string, (const char *fmt, const char *value, char **out, SiftErrBuf *err), *out = ap_fmt_one(fmt, value, 0, true))
AP_PG_CALL(sift_ap_format_int, (const char *fmt, int value, char **out, SiftErrBuf *err), *out = ap_fmt_one(fmt, NULL, value, false))
AP_PG_CALL(sift_ap_report_error, (int code, const char *msg, SiftErrBuf *err), ereport(ERROR, (errcode(code), errmsg("%s", msg))))
