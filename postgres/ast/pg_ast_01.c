/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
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
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/gen/gen.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "bm25/ffi.h"
#include "col/pg.h"
#include "postgres/pg_plan.h"
#include "port/pg_bitutils.h"
#include "utils/datum.h"
#include "utils/builtins.h"
#include "core/ffi.h"
#include "postgres/ffi.h"

/* check-memory: allow-allocs planner AST/path nodes live in PG statement contexts */




typedef struct ApFieldDesc {
	uint32_t	off;
	uint8_t		sz;
	uint8_t		sgn;
} ApFieldDesc;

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
	FDS(Query, queryId), FD(Query, commandType), FD(Query, rtable), FD(Query, jointree), FD(Query, targetList),
	FD(Query, setOperations), FD(Query, cteList), FD(Query, groupClause), FD(Query, groupingSets),
	FD(Query, groupDistinct), FD(Query, windowClause), FD(Query, havingQual), FD(Query, distinctClause),
	FD(Query, hasDistinctOn), FD(Query, sortClause), FD(Query, limitCount), FD(Query, limitOffset),
	FD(Query, limitOption), FD(Query, hasSubLinks), FD(Query, hasAggs), FD(Query, hasRecursive),
	FD(Query, hasWindowFuncs), FD(Query, hasTargetSRFs), FD(Query, hasModifyingCTE), FD(Query, hasRowSecurity),
	FD(Query, rowMarks), FD(Query, rteperminfos),
#if PG_VERSION_NUM >= 180000
	FD(Query, hasGroupRTE),
#else
	FD0,
#endif
	FD(RangeTblEntry, rtekind), FD(RangeTblEntry, relid), FD(RangeTblEntry, relkind), FD(RangeTblEntry, inh),
	FD(RangeTblEntry, lateral), FD(RangeTblEntry, self_reference), FD(RangeTblEntry, security_barrier),
	FD(RangeTblEntry, inFromCl), FD(RangeTblEntry, jointype), FD(RangeTblEntry, ctelevelsup),
	FD(RangeTblEntry, ctename), FD(RangeTblEntry, subquery), FD(RangeTblEntry, values_lists),
	FD(RangeTblEntry, functions), FD(RangeTblEntry, tablefunc), FD(RangeTblEntry, tablesample),
	FD(RangeTblEntry, securityQuals), FD(RangeTblEntry, alias), FD(RangeTblEntry, eref),
	FD(RangeTblEntry, funcordinality), FD(RangeTblEntry, coltypes), FD(RangeTblEntry, coltypmods),
	FD(RangeTblEntry, colcollations), FD(RangeTblEntry, joinaliasvars),
#if PG_VERSION_NUM >= 180000
	FD(RangeTblEntry, groupexprs),
#else
	FD0,
#endif
	FD(Alias, aliasname), FD(Alias, colnames), FD(CommonTableExpr, ctename), FD(CommonTableExpr, ctematerialized),
	FD(CommonTableExpr, cterecursive), FDS(CommonTableExpr, cterefcount), FD(CommonTableExpr, ctequery),
	FD(JoinExpr, larg), FD(JoinExpr, rarg), FD(JoinExpr, quals), FD(JoinExpr, jointype), FD(JoinExpr, rtindex),
	FD(JoinExpr, alias), FD(JoinExpr, usingClause), FD(FromExpr, fromlist), FD(FromExpr, quals),
	FD(RangeTblRef, rtindex), FD(SetOperationStmt, op), FD(SetOperationStmt, all), FD(SetOperationStmt, larg),
	FD(SetOperationStmt, rarg), FD(SetOperationStmt, colTypes), FD(SetOperationStmt, colTypmods),
	FD(SetOperationStmt, colCollations), FD(TargetEntry, expr), FDS(TargetEntry, resno), FD(TargetEntry, resjunk),
	FD(TargetEntry, ressortgroupref), FD(TargetEntry, resname), FD(Var, varno), FDS(Var, varattno),
	FD(Var, varlevelsup), FD(Var, vartype), FD(Var, varcollid), FD(Var, varnullingrels), FD(Const, constisnull),
	FD(Const, consttype), FD(Const, constvalue), FD(Aggref, aggfnoid), FD(Aggref, agglevelsup), FD(Aggref, aggkind),
	FD(Aggref, aggtype), FD(Aggref, aggcollid), FD(Aggref, args), FD(Aggref, aggdirectargs), FD(Aggref, aggfilter),
	FD(Aggref, aggorder), FD(Aggref, aggdistinct), FD(SubLink, subLinkType), FD(SubLink, subselect),
	FD(SubLink, testexpr), FD(FuncExpr, funcid), FDS(FuncExpr, location), FD(FuncExpr, funcresulttype),
	FD(FuncExpr, funccollid), FD(FuncExpr, inputcollid), FD(FuncExpr, funcvariadic), FD(FuncExpr, funcretset),
	FD(FuncExpr, args), FD(OpExpr, opno), FD(OpExpr, opfuncid), FD(OpExpr, args), FD(OpExpr, opretset),
	FD(ScalarArrayOpExpr, opno), FD(ScalarArrayOpExpr, opfuncid), FD(ScalarArrayOpExpr, useOr),
	FD(ScalarArrayOpExpr, args), FD(BoolExpr, boolop), FD(BoolExpr, args), FD(BooleanTest, booltesttype),
	FD(BooleanTest, arg), FD(NullTest, nulltesttype), FD(NullTest, argisrow), FD(NullTest, arg), FD(RelabelType, arg),
	FD(CoerceViaIO, arg), FD(CoerceViaIO, resulttype), FD(ArrayCoerceExpr, arg), FD(FieldSelect, arg),
	FD(SubscriptingRef, refexpr), FD(CoalesceExpr, args), FD(PlaceHolderVar, phexpr), FD(PlaceHolderVar, phlevelsup),
	FD(PlaceHolderVar, phnullingrels), FD(GroupingFunc, agglevelsup), FD(CaseExpr, arg), FD(CaseExpr, args),
	FD(CaseWhen, expr), FD(RowCompareExpr, opnos), FD(RangeTblFunction, funcexpr), FD(RangeTblFunction, funcparams),
	FDS(RangeTblFunction, funccolcount), FD(RangeTblFunction, funccolnames), FD(RangeTblFunction, funccoltypes),
	FD(RangeTblFunction, funccoltypmods), FD(RangeTblFunction, funccolcollations), FD(WindowClause, partitionClause),
	FD(WindowClause, startOffset), FD(WindowClause, endOffset), FD(SortGroupClause, tleSortGroupRef),
	FDS(SubPlan, plan_id), FD(SubPlan, subLinkType), FD(SubPlan, plan_name), FD(SubPlan, args), FD(SubPlan, parParam),
	FD(AlternativeSubPlan, subplans), FD(PlannedStmt, planTree), FD(PlannedStmt, rtable), FD(PlannedStmt, subplans),
	FD(Plan, total_cost), FD(Plan, plan_rows), FDS(Plan, plan_width), FD(Plan, parallel_aware),
	FD(Plan, async_capable), FD(Plan, qual), FD(Plan, targetlist), FD(Plan, lefttree), FD(Plan, righttree),
	FD(Plan, initPlan), FD(Plan, extParam), FD(Scan, scanrelid), FD(Join, jointype), FD(Join, joinqual),
	FD(Hash, hashkeys), FD(HashJoin, hashclauses), FD(HashJoin, hashkeys), FD(MergeJoin, mergeclauses),
	FD(NestLoop, nestParams), FD(Agg, aggstrategy), FD(Agg, groupingSets), FD(WindowAgg, startOffset),
	FD(WindowAgg, endOffset), FD(Result, resconstantqual), FD(SubqueryScan, subplan), FDS(CteScan, ctePlanId),
	FD(IndexScan, indexid), FD(IndexScan, indexqual), FD(IndexScan, indexorderby), FD(IndexOnlyScan, indexid),
	FD(IndexOnlyScan, indexqual), FD(IndexOnlyScan, indexorderby), FD(CustomScan, custom_plans),
	FD(CustomScan, custom_relids), FD(CustomScan, custom_exprs), FD(Append, appendplans), FD(MergeAppend, mergeplans),
	FD(BitmapAnd, bitmapplans), FD(BitmapOr, bitmapplans), FD(FunctionScan, functions), FDS(Sort, numCols),
	FD(Sort, sortOperators), FD(Sort, sortColIdx), FD(IncrementalSort, sort), FD(PlannerInfo, parent_root),
	FD(PlannerInfo, parse), FD(PlannerInfo, query_level), FD(PlannerInfo, simple_rte_array),
	FD(PlannerInfo, simple_rel_array), FDS(PlannerInfo, simple_rel_array_size), FD(RelOptInfo, relid),
	FD(RelOptInfo, relids), FD(RelOptInfo, notnullattnums), FD(RelOptInfo, tuples), FDS(RelOptInfo, max_attr),
	FD(RelOptInfo, indexlist), FD(IndexOptInfo, indexprs), FD(IndexOptInfo, indexkeys), FDS(IndexOptInfo, ncolumns),
	FDS(IndexOptInfo, nkeycolumns), FD(IndexOptInfo, opfamily), FD(IndexOptInfo, sortopfamily),
	FD(IndexOptInfo, indpred), FD(IndexOptInfo, unique), FD(VariableStatData, rel), FD(ScanMemo, with_queries),
	FD(CteRead, scannable), FD(CteRead, mat_agg_producer), FD(CteRead, inlined), FDS(CteRead, copies),
	FDS(CteRead, expanded_copies), FD(CteRead, body_copies), FD(CteRead, raises_below), FD(CteRead, raises),
	FD(CteRead, deps), FD(CteCopies, read), FDS(CteCopies, copies), FD(CteWalk, proof_cx), FD(CteWalk, folded_cache),
	FD(ScanWalk, rewrite), FD(AggPlan, root), FD(AggPlan, rel), FD(AggPlan, relid), FD(AggPlan, is_table),
	FD(AggPlan, index), FD(AggPlan, colrel), FD(AggPlan, ops), FD(AggPlan, sch), FD(AggPlan, leaves),
	FD(AggPlan, tab_att), FD(AggPlan, xseed), FD(AggPlan, elem_rel), FD(AggPlan, spec), FD(AggPlan, unmatched_null),
	FD(AggPlan, pg_derive), FD(AggPlan, derive_raises), FD(AggPlan, members), FD(AggPlan, numeric_paths),
	FDS(AggPlan, pair_doc), FD(AggPlan, why), FD(AggPlan, why_at), FD(AggPlan, generated),
	FD(AggPlan, generated_loaded), FDS(SiftAggCol, attno), FD(SiftAggCol, typid), FDS(SiftAggCol, scale),
	FDS(SiftAggCol, jleaf), FDS(SiftAggCol, jmember), FD(SiftAggCol, jsonb_cast), FD(SiftAggSpec, jmembers),
	FD(SiftAggSpec, gen_written), FD(SiftAggSpec, genref), FD(SiftAggExt, unnest), FDS(SiftAggExt, ndims),
	FDS(SiftAggExt, series.lo), FD(SiftAggExt, resid), FD(SiftAggExt, kexpr), FD(SiftAggExt, jexpr),
	FD(SiftAggExt, elem.fn), FD(SiftAggExt, elem.left), FD(SiftAggExt, elem.semi), FD(SiftAggExt, elem.key),
	FDS(SiftAggExt, elem.attno), FDS(SiftStoreSchema, natts), FD(SiftStoreSchema, atts), FD(SiftStoreSchema, leaves),
	FD(SiftStoreSchema, att_first), FD(SiftStoreSchema, att_nleaves), FD(SiftStoreSchema, att_opfamily),
	FD(SiftColRel, json), FD(SiftAggXDim, mode), FD(SiftAggXDim, first_row), FD(SiftAggXDim, probed),
	FD(CommonTableExpr, ctecolnames), FD(CommonTableExpr, ctecoltypes), FD(CommonTableExpr, ctecoltypmods),
	FD(CommonTableExpr, ctecolcollations), FDS(CommonTableExpr, location), FD(SiftAggExt, dim), FD(SiftAggExt, on),
	FD(SiftAggCol, derive), FD(SiftAggCol, collid), FD(SiftAggDerive, kind), FD(SiftAggDerive, aux),
	FDS(SiftAggDerive, src.attno), FDS(SubLink, location), FDS(NullTest, location), FD(CaseTestExpr, typeId),
	FDS(CaseTestExpr, typeMod), FD(CaseTestExpr, collation), FD(IndexOptInfo, hypothetical), FD(SiftColRel, schema),
	FD(SiftColRel, first), FD(SiftColRel, nleaves), FD(SiftColRel, stale),

	/* 318+: Extended unified PG AST / Planner / Path / Plan / State fields */
	FDS(Var, vartypmod), FD(Var, varnosyn), FDS(Var, varattnosyn), FDS(Var, location), FDS(Const, consttypmod),
	FDS(Const, constlen), FD(Const, constbyval), FD(Const, constcollid), FD(Param, paramkind), FDS(Param, paramid),
	FD(Param, paramtype), FDS(Param, paramtypmod), FD(Param, paramcollid), FDS(Param, location),
	FD(OpExpr, opresulttype), FD(OpExpr, opcollid), FD(OpExpr, inputcollid), FDS(OpExpr, location),
	FD(FuncExpr, funcformat), FDS(BoolExpr, location), FDS(BooleanTest, location), FD(CaseExpr, casetype),
	FD(CaseExpr, casecollid), FD(CaseExpr, defresult), FDS(CaseExpr, location), FD(CaseWhen, result),
	FDS(CaseWhen, location), FD(ScalarArrayOpExpr, inputcollid), FDS(ScalarArrayOpExpr, location),
	FD(DistinctExpr, opno), FD(DistinctExpr, opfuncid), FD(DistinctExpr, inputcollid), FD(DistinctExpr, args),
	FD(RelabelType, resulttype), FDS(RelabelType, resulttypmod), FD(RelabelType, resultcollid),
	FD(CoerceViaIO, resultcollid), FD(CoerceViaIO, coerceformat), FD(PlaceHolderVar, phid),
	FD(PlaceHolderVar, phrels), FDS(SubLink, location), FD(SubLink, operName), FD(SubPlan, useHashTable),
	FD(SubPlan, testexpr), FD(SubPlan, setParam), FD(SubPlan, paramIds), FD(SubPlan, startup_cost),
	FD(SubPlan, per_call_cost), FD(Aggref, aggargtypes), FD(Aggref, aggtranstype), FD(Aggref, inputcollid),
	FD(Aggref, aggstar), FD(Aggref, aggvariadic), FD(Aggref, aggsplit), FDS(Aggref, aggno), FDS(Aggref, aggtransno),
	FDS(Aggref, location), FD(WindowFunc, winfnoid), FD(WindowFunc, wintype), FD(WindowFunc, wincollid),
	FD(WindowFunc, inputcollid), FD(WindowFunc, args), FD(WindowFunc, aggfilter), FD(WindowFunc, winref),
	FD(WindowFunc, winstar), FD(WindowFunc, winagg), FDS(WindowFunc, location), FD(WindowClause, winref),
	FD(WindowClause, orderClause), FDS(WindowClause, frameOptions), FD(GroupingFunc, refs),
	FD(CoalesceExpr, coalescetype), FD(CoalesceExpr, coalescecollid), FDS(CoalesceExpr, location),
	FD(MinMaxExpr, minmaxcollid), FD(MinMaxExpr, inputcollid), FD(RowCompareExpr, opfamilies),
	FD(RowCompareExpr, inputcollids), FD(RowCompareExpr, largs), FD(RowCompareExpr, rargs),
	FD(ArrayExpr, element_typeid), FD(ArrayExpr, elements), FD(ArrayExpr, multidims), FD(RowExpr, args),
	FD(CollateExpr, arg), FD(NullIfExpr, args), FD(SubscriptingRef, refcontainertype),
	FD(SubscriptingRef, refupperindexpr), FD(SubscriptingRef, reflowerindexpr), FD(SubscriptingRef, refassgnexpr),
	FD(JsonExpr, formatted_expr), FD(JsonExpr, path_spec), FD(JsonExpr, passing_values), FD(JsonExpr, on_empty),
	FD(JsonExpr, on_error), FD(JsonBehavior, expr), FD(Query, canSetTag), FD(Query, querySource),
	FDS(Query, stmt_location), FDS(Query, stmt_len), FD(RangeTblEntry, perminfoindex),
	FDS(RangeTblEntry, joinmergedcols), FD(RangeTblEntry, joinleftcols), FD(RangeTblEntry, joinrightcols),
	FD(RangeTblEntry, join_using_alias), FD(SetOperationStmt, groupClauses), FD(SortGroupClause, eqop),
	FD(SortGroupClause, sortop), FD(SortGroupClause, nulls_first), FD(SortGroupClause, hashable),
	FD(RestrictInfo, clause), FD(RestrictInfo, pseudoconstant), FD(RestrictInfo, is_pushed_down),
	FD(RestrictInfo, is_clone), FD(RestrictInfo, can_join), FD(RestrictInfo, security_level),
	FD(RestrictInfo, outer_relids), FD(RestrictInfo, required_relids), FD(RestrictInfo, clause_relids),
	FD(RestrictInfo, left_relids), FD(RestrictInfo, right_relids), FD(RestrictInfo, orclause),
	FD(RestrictInfo, parent_ec), FD(RestrictInfo, hashjoinoperator), FD(RestrictInfo, mergeopfamilies),
	FD(RestrictInfo, norm_selec), FD(EquivalenceClass, ec_opfamilies), FD(EquivalenceClass, ec_collation),
	FD(EquivalenceClass, ec_members), FD(EquivalenceClass, ec_sources), FD(EquivalenceClass, ec_relids),
	FD(EquivalenceClass, ec_has_const), FD(EquivalenceClass, ec_has_volatile), FD(EquivalenceClass, ec_broken),
	FD(EquivalenceMember, em_expr), FD(EquivalenceMember, em_relids), FD(EquivalenceMember, em_is_const),
	FD(EquivalenceMember, em_is_child), FD(EquivalenceMember, em_datatype), FD(PathKey, pk_eclass),
	FD(PathKey, pk_opfamily), FD(PathKey, pk_nulls_first), FD(PathTarget, exprs), FDS(PathTarget, width),
	FD(PathTarget, cost.startup), FD(PathTarget, cost.per_tuple), FD(SpecialJoinInfo, min_lefthand),
	FD(SpecialJoinInfo, min_righthand), FD(SpecialJoinInfo, syn_lefthand), FD(SpecialJoinInfo, syn_righthand),
	FD(SpecialJoinInfo, jointype), FD(SpecialJoinInfo, ojrelid), FD(SpecialJoinInfo, commute_above_l),
	FD(SpecialJoinInfo, commute_above_r), FD(SpecialJoinInfo, commute_below_r), FD(AppendRelInfo, parent_relid),
	FD(AppendRelInfo, child_relid), FD(AppendRelInfo, translated_vars), FD(PlannerParamItem, paramId),
	FDS(NestLoopParam, paramno), FD(NestLoopParam, paramval), FD(GroupPathExtraData, havingQual),
	FD(JoinPathExtraData, restrictlist), FD(JoinPathExtraData, sjinfo), FD(JoinPathExtraData, inner_unique),
	FD(PlannerInfo, glob), FD(PlannerInfo, processed_groupClause), FD(PlannerInfo, processed_distinctClause),
	FD(PlannerInfo, processed_tlist), FD(PlannerInfo, eq_classes), FD(PlannerInfo, all_baserels),
	FD(PlannerInfo, all_query_rels), FD(PlannerInfo, outer_join_rels), FD(PlannerInfo, join_info_list),
	FD(PlannerInfo, group_pathkeys), FD(PlannerInfo, sort_pathkeys), FD(PlannerInfo, distinct_pathkeys),
	FD(PlannerInfo, window_pathkeys), FD(PlannerInfo, query_pathkeys), FD(PlannerInfo, placeholder_list),
	FD(PlannerInfo, init_plans), FD(PlannerInfo, plan_params), FD(PlannerInfo, append_rel_list),
	FD(PlannerInfo, rowMarks), FD(PlannerInfo, agginfos), FD(PlannerInfo, cte_plan_ids),
	FD(PlannerInfo, hasLateralRTEs), FD(PlannerInfo, hasPseudoConstantQuals), FDS(PlannerInfo, numOrderedAggs),
	FD(PlannerInfo, qual_security_level), FD(PlannerInfo, limit_tuples), FD(PlannerInfo, tuple_fraction),
	FD(PlannerInfo, planner_cxt), FD(PlannerGlobal, subplans), FD(PlannerGlobal, subroots),
	FD(PlannerGlobal, relationOids), FD(PlannerGlobal, parallelModeOK), FD(RelOptInfo, reloptkind),
	FD(RelOptInfo, rtekind), FD(RelOptInfo, baserestrictinfo), FD(RelOptInfo, joininfo), FD(RelOptInfo, pathlist),
	FD(RelOptInfo, partial_pathlist), FD(RelOptInfo, cheapest_startup_path), FD(RelOptInfo, cheapest_total_path),
	FD(RelOptInfo, reltarget), FD(RelOptInfo, reltablespace), FD(RelOptInfo, pages), FD(RelOptInfo, rows),
	FD(RelOptInfo, allvisfrac), FD(RelOptInfo, part_rels), FD(RelOptInfo, live_parts), FD(RelOptInfo, part_scheme),
	FD(RelOptInfo, subroot), FD(RelOptInfo, lateral_relids), FD(RelOptInfo, top_parent),
	FD(RelOptInfo, top_parent_relids), FD(RelOptInfo, consider_parallel), FD(RelOptInfo, has_eclass_joins),
	FD(RelOptInfo, statlist), FDS(RelOptInfo, min_attr), FD(RelOptInfo, attr_widths),
	FD(RelOptInfo, baserestrictcost.startup), FD(RelOptInfo, baserestrictcost.per_tuple), FD(IndexOptInfo, indexoid),
	FD(IndexOptInfo, relam), FD(IndexOptInfo, reltablespace), FD(IndexOptInfo, pages), FD(IndexOptInfo, tuples),
	FD(IndexOptInfo, predOK), FD(IndexOptInfo, immediate), FD(IndexOptInfo, amsearcharray),
	FD(IndexOptInfo, opcintype), FD(IndexOptInfo, indexcollations), FD(IndexOptInfo, indrestrictinfo),
	FD(Path, pathtype), FD(Path, parent), FD(Path, pathtarget), FD(Path, param_info), FD(Path, parallel_aware),
	FD(Path, parallel_safe), FDS(Path, parallel_workers), FD(Path, rows), FD(Path, startup_cost),
	FD(Path, total_cost), FD(Path, pathkeys), FD(ParamPathInfo, ppi_req_outer), FD(ParamPathInfo, ppi_clauses),
	FD(CustomPath, flags), FD(CustomPath, custom_paths), FD(CustomPath, custom_private), FD(CustomPath, methods),
	FD(JoinPath, jointype), FD(JoinPath, inner_unique), FD(JoinPath, outerjoinpath), FD(JoinPath, innerjoinpath),
	FD(JoinPath, joinrestrictinfo), FD(HashPath, path_hashclauses), FD(MergePath, path_mergeclauses),
	FD(MergePath, innersortkeys), FD(IndexPath, indexinfo), FD(IndexPath, indexclauses), FD(IndexClause, rinfo),
	FDS(IndexClause, indexcol), FD(BitmapHeapPath, bitmapqual), FD(BitmapAndPath, bitmapquals),
	FD(BitmapOrPath, bitmapquals), FD(AppendPath, subpaths), FD(MergeAppendPath, subpaths), FD(SortPath, subpath),
	FD(ProjectionPath, subpath), FD(MaterialPath, subpath), FD(MemoizePath, subpath), FD(MemoizePath, param_exprs),
	FD(UniquePath, subpath),
#if PG_VERSION_NUM < 190000
	FD(UniquePath, umethod),
#else
	FD0,
#endif
	FD(SubqueryScanPath, subpath), FD(LimitPath, subpath), FD(LimitPath, limitOffset), FD(LimitPath, limitCount),
	FD(LockRowsPath, subpath), FD(AggPath, subpath), FD(AggPath, aggstrategy), FD(AggPath, numGroups),
	FD(GroupPath, subpath), FD(GroupingSetsPath, subpath), FD(GroupingSetsPath, aggstrategy),
	FD(GroupingSetsPath, rollups), FD(WindowAggPath, subpath), FD(WindowAggPath, winclause), FD(GatherPath, subpath),
	FD(GatherMergePath, subpath), FD(ProjectSetPath, subpath), FD(ModifyTablePath, subpath),
	FD(RecursiveUnionPath, leftpath), FD(RecursiveUnionPath, rightpath),
#if PG_VERSION_NUM >= 180000
	FD(SetOpPath, leftpath), FD(SetOpPath, rightpath),
#else
	FD(SetOpPath, subpath),
	FD0,
#endif
	FD(CustomScan, flags), FD(CustomScan, custom_scan_tlist), FD(CustomScan, custom_private), FD(CustomScan, methods),
	FD(PlannedStmt, commandType), FD(Plan, allParam), FD(IndexScan, indexqualorig), FD(IndexScan, indexorderbyorig),
	FD(IndexScan, indexorderbyops), FD(IndexScan, indexorderdir), FD(IndexOnlyScan, recheckqual),
	FD(IndexOnlyScan, indextlist), FD(IndexOnlyScan, indexorderdir), FD(BitmapHeapScan, bitmapqualorig),
	FD(BitmapIndexScan, indexid), FD(Limit, limitOffset), FD(Limit, limitCount), FD(Limit, limitOption),
	FD(ValuesScan, values_lists), FD(CteScan, cteParam), FD(Join, inner_unique), FD(HashJoin, hashoperators),
	FD(HashJoin, hashcollations), FD(PlanState, plan), FD(PlanState, state), FD(PlanState, instrument),
	FD(PlanState, qual), FD(PlanState, ps_ExprContext), FD(PlanState, ps_ProjInfo), FD(PlanState, subPlan),
	FD(PlanState, chgParam), FD(ScanState, ss_currentRelation), FD(CustomScanState, custom_ps),
	FD(SubqueryScanState, subplan), FD(IndexScanState, iss_RelationDesc), FD(IndexOnlyScanState, ioss_RelationDesc),
	FD(BitmapIndexScanState, biss_RelationDesc), FD(CteScanState, cteplanstate), FD(EState, es_snapshot),
	FD(EState, es_param_list_info), FD(EState, es_query_cxt), FD(ExprContext, ecxt_scantuple),
	FD(ExprContext, ecxt_innertuple), FD(ExprContext, ecxt_outertuple), FD(ExprContext, ecxt_per_tuple_memory),
	FD(ExplainState, analyze), FD(AggPlan, pg_input), FD(AggPlan, out), FD(AggPlan, dim_rels), FD(AggPlan, sub_qual),
	FD(AggPlan, key_quals), FD(AggPlan, tests), FD(AggPlan, test_dims), FD(AggPlan, elem_map),
	FD(AggPlan, scan_tlist), FD(AggPlan, batch_ok), FD(AggPlan, check_path_avg), FD(AggPlan, elem_stream),
	FD(AggPlan, kexpr_raises), FD(AggPlan, spec.route), FD(AggPlan, spec.ext), FD(AggPlan, spec.nparts),
	FD(AggPlan, spec.key_share), FD(AggPlan, spec.key_runs), FD(SiftAggSpec, relid), FD(SiftAggSpec, is_table),
	FD(SiftAggSpec, indexqual), FD(SiftAggSpec, scope_weights), FD(SiftAggSpec, ext), FD(SiftAggSpec, route),
	FD(SiftAggSpec, exec), FDS(SiftAggSpec, naggs), FDS(SiftAggSpec, nkeys), FDS(SiftAggSpec, nsets),
	FD(SiftAggSpec, tid_range), FD(SiftAggSpec, tid_lo), FD(SiftAggSpec, tid_hi), FD(SiftAggRelSource, reloid),
	FD(SiftAggRelSource, is_table), FD(SiftAggRelSource, ix), FD(SiftAggRelSource, part_att),
	FD(SiftAggScopeRoute, next), FD(SiftAggScopeRoute, keys), FD(SiftAggScopeRoute, summary_oid),
	FD(SiftAggResolver, column), FD(SiftAggResolver, ctx), FD(SiftAggResolver, arith_ok), FD(SiftColSchema, ncols),
	FD(SiftColSchema, connected), FD(SiftColSchema, cols), FD(SiftColRel, natts), FD(SiftStoreOps, zone),
	FD(SiftStoreOps, order), FD(SiftStoreOps, jsonb), FD(SiftStoreOps, scope), FD(SiftStoreOps, leaf_holds),
	FD(SiftAggAggPrice, range_prune), FD(SiftRefusalCandidate, amoid), FD(SiftRefusalCandidate, indexoid),
	FD(SiftRefusalCandidate, coverage), FD(SiftRefusalCandidate, linked_ratio),
	FDS(SiftRefusalCandidate, cube_ordinal), FD(SiftScopeMemoSlot, cx), FD(SiftScopeMemoSlot, used),
	FD(SiftScopeMemoRing, ring), FD(SiftScopeMemoRing, n), FD(SiftScopeMemoRing, stride), FD(PlanState, lefttree),
	FD(PlanState, righttree), FD(Query, hasForUpdate), FD(Plan, parallel_safe), FD(ScanState, ss_ScanTupleSlot),
	FD(AggPlan, route_why), FD(PlannerInfo, upper_targets[UPPERREL_GROUP_AGG]), FD(AggPlan, pair_src),
	FDS(AggPlan, dead_dim_idx), FD(AggPlan, dead_dim_startup), FD(AggPlan, dead_dim_total),
	FD(AggPlan, ext_no_fanout), FD(AggPlan, ext_on_keeps_fact), FD(AggPlan, lift_rows), FD(SiftAggState, spec),
	FD(SiftAggState, pg_fallback), FD(SiftAggState, css.custom_ps), FD(SiftAggState, css.ss.ss_ScanTupleSlot),
	FDS(AppendState, as_nplans), FD(AppendState, as_syncdone), FD(AppendState, as_pstate),
	FD(AppendState, appendplans), FD(IncrementalSortPath, spath.subpath), FD(SQLValueFunction, op),
	FD(SiftStoreOps, conn), FD(SiftAggResolver, elem_relid), FD(AggPlan, gen_vars), FDS(AggPlan, jexpr_order),
	FDS(AggPlan, jexpr_last_order), FD(AggPlan, jexpr_unordered), FD(AggPlan, heap_rows), FD(AggPlan, freg),
	FD(SiftAggExt, jexpr_row), FD(SiftAggExt, cut_equi_only), FD(SiftAggExt, quals_first),
	FD(SiftAggExt, empty_reads), FD(SiftAggExt, dim_empty_none), FD(SiftAggExt, first_quals),
	FD(SiftAggExt, row_tests), FDS(SiftAggSpec, nderive), FDS(SiftAggSpec, nfcols), FDS(SiftAggSpec, nfilters),
	FD(SiftAggSpec, filter), FD(SiftAggSpec, pgexpr), FDS(SiftAggSpec, lock_k), FDS(SiftAggSpec, par_workers),
	FD(SiftAggSpec, par_strategy), FDS(SiftAggSpec, nord), FD(SiftAggSplitQuals, text),
	FD(SiftAggSplitQuals, has_machine), FD(SiftAggRel, relid), FD(SiftAggRel, table), FD(SiftAggRel, index),
	FD(SiftAggRel, colrel), FD(SiftAggRel, ops), FD(SiftAggRel, notnull), FD(SiftAggRel, numeric_paths),
	FD(SiftAggRel, int_casts), FD(Sort, collations), FD(Sort, nullsFirst), FDS(Unique, numCols),
	FD(Unique, uniqColIdx), FD(PlanState, initPlan), FD(SiftStarRadix, parts), FD(SiftStarRadix, nnull),
	FD(SiftAggPipe, held), FDS(SiftAggState, nsources), FD(SiftAggState, sources), FD(SiftAggExec, item),
	FD(SiftRsOwned, ptr), FD(EState, es_plannedstmt), FD(EState, es_param_exec_vals), FD(AggGen, spec),
	FD(AggGen, cx), FD(AggGen, tmp), FD(AggGen, as), FD(AggGen, sorted), FD(AggGenAgg, ref), FD(AggGenAgg, rbyval),
	FDS(AggGenAgg, rlen), FD(AggGenAgg, initnull), FD(AggGenAgg, transtype), FD(AggGenAgg, strict),
	FD(AggGenAgg, has_combine), FD(AggGenAgg, sort), FD(AggGenAgg, mode), FD(AggGenAgg, nsid), FD(AggGenAgg, initval),
	FD(AggGenAgg, dir), FD(AggGenAgg, dirnull), FD(AggGenAgg, cx), FD(AggGenAgg, hll_vec), FD(SiftStarLazy, cx),
	FD(SiftStarLazy, dim_cx), FD(SiftStarLazy, probe_cx), FD(SiftStarLazy, snapshot), FD(SiftStarLazy, orig_budget),
	FD(SiftStarLazy, memo_cap), FD(SiftStarLazy, memo_used), FD(SiftStarLazy, memo_arena),
	FD(SiftStarLazy, memo_arena_used), FD(SiftStarLazy, memo_arena_cap), FD(SiftStarLazy, shared),
	FD(SiftStarLazy, can_range), FD(SiftStarLazy, shared_pay_mask), FD(SiftStarLazy, slot),
	FD(SiftStarLazy, best_slot), FD(SiftStarLazy, qual), FD(SiftStarLazy, econtext), FDS(SiftStarLazy, npay),
	FD(SiftStarLazy, heap), FD(SiftStarLazy, index), FD(SiftStarLazy, limit_ps), FD(SiftStarLazy, iss_ps),
	FD(SiftStarLazy, close_index), FD(SiftStarLazy, shared_hit), FD(SiftStarLazy, range_ge_proc),
	FD(SiftStarLazy, range_le_proc), FD(SiftStarLazy, memo), FD(SiftStarLazy, rd), FD(SiftStarLazy, spec),
	FD(SiftAggStarRun, qcx), FD(SiftAggStarRun, css), FD(SiftAggStarRun, ps), FD(SiftAggFirstRow, qual),
	FD(SiftAggScanSrc, index), FD(SiftAggScanSrc, ops), FD(SiftAggCompileSnap, nderive),
	FD(SiftAggCompileSnap, derive_raises), FD(SiftAggCompileSnap, nfcols), FD(SiftAggCompileSnap, nfilters),
	FD(SiftAggCompileSnap, nfreg), FD(SiftAggCompileSnap, npgexpr), FD(SiftAggCompileSnap, njmembers),
	FD(SiftAggCompileSnap, jexpr_last_order), FD(SiftAggCompileSnap, jexpr_unordered),
	FD(SiftAggCompileSnap, heap_rows), FD(SiftStarLazy, idx_col), FD(SiftStarLazy, key_eq_proc),
	FD(SiftStarLazy, const_skey), FD(SiftStarLazy, pay_attnum), FD(SiftStarLazy, col_to_key),
	FD(SiftStarLazy, shared_pay_map), FD(SiftStarLazy, spec.qual_nodes), FD(SiftStarLazy, rd.shape),
	FD(PathTarget, sortgrouprefs), FD(SiftAggInput, is_table), FD(SiftAggInput, indexoid), FD(SiftStoreOps, name),
	FD(AggGenAgg, ordered), FD(AggGenAgg, distinct), FD(ExplainState, verbose), FD(PlaceHolderInfo, ph_eval_at),
	FD(PlaceHolderInfo, ph_var), FD(Aggref, aggpresorted), FD(StatisticExtInfo, kind), FD(RelOptInfo, eclass_indexes),
	FD(PlannerGlobal, boundParams), FD(RestrictInfo, outer_is_left), FD(RestrictInfo, outer_selec),
	FD(SpecialJoinInfo, semi_rhs_exprs), FD(SpecialJoinInfo, semi_operators), FD(PlannedStmt, permInfos),
	FD(SiftAggSpec, set_mask), FD(SiftAggSpec, derived_preagg), FD(SiftAggSpec, derived_list_preagg),
	FD(SiftAggSpec, text_indexoid), FD(SiftAggSpec, text_queries), FD(SiftAggSpec, marker), FD(SiftAggSpec, vqual),
	FDS(SiftAggExt, elem.group_leaf), FD(SiftAggExt, elem.image), FD(SiftAggExt, rcol), FD(SiftAggExt, series.type),
	FD(SiftAggExt, series.left), FDS(SiftAggExt, series.step), FDS(SiftAggExt, series.hi), FD(AggPlan, in_filter),
	FD(AggPlan, key_bit), FD(AggPlan, scan), FD(AggPlan, text), FD(AggPlan, text_queries), FD(AggPlan, text_quals),
	FD(AggPlan, score_ok), FD(AggPlan, no_rewrite), FD(AggPlan, par_only), FD(SiftTextQual, like),
	FD(SiftTextQual, negate), FD(SiftTextQual, shape), FD(SiftTextQual, bytes), FD(SiftTextQual, len),
	FD(SiftTextQual, needle), FD(SiftAggCall, kind), FD(SiftAggCall, sep), FD(SiftAggCall, arg.typid),
	FDS(SiftAggCall, arg.jleaf), FD(SiftRefusalNote, slug), FD(SiftRefusalNote, candidate_oid), FD(CteWalk, memo),
	FD(CteWalk, top), FD(CteWalk, scope_only), FD(CteWalk, union_collapsed), FD(CteWalk, keep_materialized),
	FD(CteWalk, safe_queries), FD(CteWalk, fence_rtes), FD(CteWalk, deferred_fence_rtes), FD(CteWalk, hoist_reads),
	FD(CteWalk, join_origins), FD(CteWalk, full_join_order_needed), FD(CteWalk, serial_append_needed),
	FD(CteWalk, union_exact_bounded), FD(CteWalk, union_raising_rels), FD(CteWalk, materialized_agg),
	FD(CteWalk, scope_dimensions), FD(CteWalk, plain_dimension), FD(CteWalk, materialized_lateral),
	FD(CteWalk, share_lateral), FD(CteWalk, lateral_share_eligible), FD(CteWalk, shared_lateral_names),
	FDS(CteWalk, found), FDS(CteWalk, scope_keys), FDS(CteWalk, hoisted), FD(SiftAggJoinShape, fact),
	FD(SiftAggJoinShape, resid), FD(SiftAggJoinShape, series), FD(SiftAggJoinShape, elem),
	FD(SiftAggJoinShape, elem_left), FDS(SiftAggJoinShape, nd), FDS(SiftAggStep, us), FD(SiftAggStep, zone),
	FD(SiftAggFuseArm, spec), FDS(SiftAggFuseArm, lead_att), FD(SiftAggFuseArm, quals), FD(SiftAggFuseArm, jsonqual),
	FD(SiftAggFuseArm, may_union), FDS(SiftAggFuseArm, key_set.n), FD(SiftAggFuseCohort, same_keys),
	FDS(SiftAggFuseCohort, narms), FDS(SiftAggFuseCohort, union_keys.n), FDS(SiftAggMarker, ord),
	FDS(SiftAggMarker, member_col), FD(SiftAggMarker, keys), FD(SiftAggMarker, why), FD(SiftAggMarker, left),
	FD(SiftAggMarker, router), FD(SiftAggMarker, qual), FD(SiftAggMarker, members), FD(SiftAggMarker, units_skipped),
	FD(ScopePlan, root), FD(ScopePlan, fact), FD(ScopePlan, leaf), FD(ScopePlan, index), FD(ScopePlan, leaf_index),
	FD(ScopePlan, summary_index), FD(ScopePlan, irel), FD(ScopePlan, summary), FD(ScopePlan, ops),
	FD(ScopePlan, scope), FD(ScopePlan, table_opfamily), FDS(ScopePlan, bin_qual_meas), FD(ScopePlan, bin_qual_mask),
	FD(ScopePlan, bin_band_expr), FD(ScopePlan, has_distinct_agg), FD(ScopePlan, spec.map_each),
	FDS(ScopePlan, spec.nbin_bands), FDS(ScopePlan, spec.bin_band_meas), FD(ScopePlan, spec.bin_band_vals),
	FDS(ScopePlan, spec.naggs), FDS(ScopePlan, spec.ncols), FD(ScopePlan, spec.has_dim_usage),
	FD(ScopePlan, spec.map_agg_mask), FDS(ScopePlan, spec.nlookups), FD(ScopePlan, spec.by_member),
	FD(ScopePlan, spec.by_key), FD(ScopePlan, spec.by_month), FDS(ScopePlan, spec.ngroup_dims),
	FDS(ScopePlan, spec.nkey_rel_groups), FD(ScopePlan, spec.grouped_const), FD(ScopePlan, spec.member_rollup),
	FDS(ScopePlan, spec.nperiods), FDS(ScopePlan, spec.ntopk_dims), FD(ScopePlan, spec.list_cube),
	FD(ScopePlan, spec.map_meas), FD(ScopePlan, spec.period_labels), FD(ScopePlan, spec.topk_dim_exprs),
	FD(ScopePlan, spec.map_slot_vals), FD(ScopePlan, spec.lc_filter_vals), FDS(ScopePlan, layout.member_col),
	FD(SiftAggWindowSpec, partsort), FD(SiftAggWindowSpec, winx), FD(SiftAggAggPrice, rows_in_units),
	FD(SiftAggAggPrice, granule_rows), FD(SiftAggScopeRoute, share), FD(SiftAggScopeRoute, why),
	FD(SiftCardStatsView, n_sample), FD(SiftCardStatsView, total_granules), FD(SiftCardStatsView, ncols),
	FD(SiftAggSpec, nparts), FD(AggInfo, aggrefs), FDS(AggInfo, transno), FD(GroupingFunc, args),
	FDS(GroupingFunc, location), FD(ScopeSpec, summary_oid), FDS(ScopeSpec, ntopk_dims), FD(ScopeSpec, list_cube),
	FDS(ScopeSpec, nbin_bands), FD(ScopeSpec, topk_dim_exprs), FD(ScopeSpec, map_slot_vals),
	FD(ScopeSpec, bin_band_vals), FD(ScopeSpec, lc_filter_vals), FD(ScopeSpec, map_meas),
	FD(ScopeSpec, period_labels), FDS(ScopeSpec, nperiods), FDS(SiftAggXDim, nkeys), FD(SiftAggXDim, fsrc),
	FD(SiftAggXDim, kx), FD(SiftAggXDim, fatt), FD(SiftAggCol, src), FDS(SiftAggCol, dim), FD(SiftAggJoinDim, on),
	FD(SiftAggJoinDim, rel), FDS(SiftAggJoinDim, nkeys), FD(SiftAggJoinDim, probe), FD(SiftAggJoinShape, dim),
	FDS(SiftStarLazy, spec.nkeys), FDS(SiftStarLazy, spec.nconst), FD(SiftStarLazy, spec.dir),
	FDA(SiftAggFuseCohort, arms), FD(SiftAggFuseCohort, union_keys.span), FD(SiftAggScanArm, spec),
	FD(SiftAggScanSrc, heap), FDS(SiftScopeSpecs, n), FD(SiftScopeSpecs, s), FD(SiftScopeSpec, key_name),
	FDS(SiftScopeLayout, member_col), FD(SiftScopeLeg, rel), FD(SiftScopeLeg, via_rel), FDS(SiftScopeLeg, key),
	FD(ScopePlan, spec.col), FD(ScopePlan, spec.agg), FD(ScopePlan, spec.bin_band_masks), FDS(SiftAggCall, fclause),
	FDS(SiftAggCall, arg.attno), FD(CteRead, key.owner), FD(CteRead, key.cte), FD(AggPlan, series_rel),
	FD(SiftAggSpec, jsonqual), FD(IndexOptInfo, indextlist), FD(SiftStoreOps, schema), FD(SiftStoreOps, cached_open),
	FD(SiftStoreOps, preagg), FD(SiftStoreOps, hybrid), FD(SiftStoreOps, range_prune),
	FD(SiftJsonbOps, path_declared), FD(SiftJsonbOps, exact_values), FD(SiftJsonbOps, path_casts),
	FD(SiftJsonbOps, int_casts), FD(SiftJsonbOps, key_exists), FD(SiftJsonbOps, key_presence),
	FD(SiftJsonbOps, key_leaf), FD(SiftJsonbOps, member_leaf), FD(SiftJsonbOps, unnest_run),
	FD(SiftJsonbOps, unnest_two_level), FD(SiftScopeOps, readable), FD(SiftScopeOps, readiness),
	FD(SiftScopeOps, derived_readiness), FD(SiftScopeOps, nscopes), FD(SiftScopeOps, derived_layout),
	FD(SiftScopeOps, build_router), FD(SiftScopeOps, build_member_router), FD(SiftScopeOps, router_counts),
	FD(SiftScopeOps, router_nparts), FD(SiftScopeOps, router_intersect), FD(SiftScopeOps, router_equal),
	FD(SiftScopeOps, route_key), FD(SiftScopeOps, route_member), FD(SiftScopeOps, key_rows),
	FD(SiftScopeOps, route_share_est), FD(SiftScopeOps, members_covered), FD(SiftScopeOps, topk_window_in_reach),
	FD(SiftScopeOps, key_summary_state), FD(SiftScopeOps, ring_col), FD(SiftScopeOps, exec),
	FD(SiftScopeOps, key_members), FD(SiftScopeOps, probe_members), FD(SiftZoneOps, compile_quals),
	FD(SiftZoneOps, bind_quals), FD(SiftZoneOps, quals_keys), FD(SiftZoneOps, scan_table), FD(SiftZoneOps, scan_run),
	FD(SiftZoneOps, table_json), FD(SiftPreaggOps, answered), FD(SiftPreaggOps, keeps_cubes),
	FD(SiftOrderOps, lead_att), FD(SiftConnOps, conn), FD(SiftConnOps, proof), FD(SiftHybridOps, numeric_keys),
	FD(SiftHybridOps, fold_begin), FD(SiftHybridOps, fold_cols), FD(SiftHybridOps, fold_end),
	FD(SiftHybridOps, fold_batch_scored), FD(SiftHybridOps, survey), FD(SiftHybridOps, scan),
	FD(SiftHybridOps, table_has_preds), FD(SiftAggJoinDim, rels), FD(SiftAggJoinDim, mode), FD(SiftAggJoinDim, key),
	FD(SiftAggJoinDim, kopno), FD(SiftAggJoinDim, kcoll), FD(SiftAggGuardDim, rels), FD(SiftAggGuardDim, mode),
	FDS(SiftAggGuardDim, nkeys), FD(SiftAggGuardDim, keys), FDS(SiftAggXDim, npay),
	FD(SiftAggXDim, scope_summary_oid), FDS(SiftAggXDim, scope_ord), FD(SiftAggXDim, scope_keys),
	FD(SiftAggXDim, kcol), FD(SiftAggXDim, kres), FD(SiftAggXDim, ftype), FD(SiftAggExt, test_inits),
	FD(SiftAggSpec, part_finish), FD(SiftAggSpec, serial_because), FD(SiftAggScanSrc, router),
	FD(SiftAggScanSrc, keys), FDS(SiftAggScanSrc, nkeys), FD(SiftAggScanSrc, rtkeys), FDS(SiftAggScanSrc, nrt),
	FD(SiftAggScanSrc, spec), FD(SiftAggScanSrc, quals), FD(SiftRefusalNote, arm), FD(SiftRefusalNote, reason),
	FD(SiftRefusalNote, candidate), FD(SiftRefusalNote, candidate_name), FD(SiftRefusalNote, candidate_am),
	FDS(SiftRefusalNote, cube_ordinal), FD(SiftRefusalNote, scan_cost), FD(SiftRefusalNote, normal_cost),
	FD(SiftRefusalNote, coverage), FD(SiftRefusalNote, linked_ratio), FD(SiftScopeSpec, fk), FD(SiftScopeSpec, rel),
	FD(SiftScopeSpec, joined), FD(SiftScopeSpec, via), FD(SiftScopeSpec, cols), FDS(SiftScopeSpec, max_multiplicity),
	FD(SiftScopeSpec, text), FD(SiftScopeRel, schema), FD(SiftScopeRel, name), FD(SiftScopeRel, a),
	FD(SiftScopeRel, b), FD(SiftScopeRel, index_name), FD(SiftAggWindowSpec, part_slot),
	FD(SiftAggWindowSpec, ord_slot), FD(SiftAggWindowSpec, part_collid), FD(SiftAggWindowSpec, ord_collid),
	FD(SiftAggWindowSpec, ps.ord), FD(SiftAggWindowSpec, ps.part_slot), FD(SiftAggWindowSpec, win.funcs),
	FD(SiftAggWindowSpec, arg_slot), FD(SiftAggWindowSpec, arg2_slot), FD(SiftAggWindowSpec, arg_typid),
	FD(SiftAggWindowSpec, res_typid), FD(SiftAggWindowSpec, arg_scale), FD(ScopeSpec, key_rel_groups),
	FD(ScopeSpec, topk_dims), FD(ScopeSpec, period_shift), FD(ScopeSpec, lookups), FD(ScopeSpec, lookup_groups),
	FD(ScopeSpec, col), FD(ScopeSpec, bound_strat), FD(ScopeSpec, agg), FDS(ScanKeyData, sk_flags),
	FDS(ScanKeyData, sk_attno), FD(ScanKeyData, sk_strategy), FD(ScanKeyData, sk_subtype),
	FD(ScanKeyData, sk_collation), FD(ScanKeyData, sk_argument), FD(IndexRuntimeKeyInfo, scan_key),
	FD(IndexRuntimeKeyInfo, key_expr), FD(IndexRuntimeKeyInfo, key_toastable), FD(TupleTableSlot, tts_values),
	FD(TupleTableSlot, tts_isnull), FD(TupleTableSlot, tts_tupleDescriptor), FD(TupleTableSlot, tts_tid),
	FD(SiftAggPgExpr, econtext), FD(SiftAggPgExpr, restype), FD(SiftAggPgExpr, isnull), FD(SiftAggPgExpr, vals),
	FDS(SiftAggPgExpr, nin), FD(SiftAggPgExpr, result_cx), FD(SiftAggPipe, dim), FD(SiftAggPipe, found),
	FD(SiftAggPipe, nparts), FD(SiftAggPipe, part), FD(SiftCardStatsView, n_scope),
	FD(SiftCardStatsView, total_live_rows), FD(SiftColCardStats, flags), FD(SiftColCardStats, total_rows),
	FD(SiftColCardStats, null_rows), FDS(SiftColCardStats, min_i64), FDS(SiftColCardStats, max_i64),
	FD(SiftColCardStats, zone_overlap_ratio), FD(SiftColCardStats, ndv_est), FD(SiftAggSource, next),
	FD(SiftAggSource, skip), FD(SiftAggSource, fetch), FD(SiftAggSource, close), FD(SiftAggSource, raise),
	FD(ForeignKeyCacheInfo, conoid), FD(ForeignKeyCacheInfo, conrelid), FD(ForeignKeyCacheInfo, confrelid),
	FDS(ForeignKeyCacheInfo, nkeys), FD(ForeignKeyCacheInfo, conkey), FD(ForeignKeyCacheInfo, confkey),
	FD(FormData_pg_aggregate, aggtransfn), FD(FormData_pg_aggregate, aggfinalfn),
	FD(FormData_pg_aggregate, aggcombinefn), FD(FormData_pg_aggregate, aggserialfn),
	FD(FormData_pg_aggregate, aggdeserialfn), FD(FormData_pg_aggregate, aggtranstype),
	FD(FormData_pg_aggregate, aggfinalextra), FD(FormData_pg_class, relam), FD(FormData_pg_class, relkind),
	FD(FormData_pg_class, reltuples), FD(FormData_pg_class, relpages), FD(FormData_pg_index, indrelid),
	FDS(FormData_pg_index, indnatts), FDS(FormData_pg_index, indnkeyatts), FD(FormData_pg_index, indisvalid),
	FD(FormData_pg_index, indisready), FD(FormData_pg_index, indislive), FD(FormData_pg_index, indkey),
	FD(RelationData, rd_rel), FD(RelationData, rd_att), FD(RelationData, rd_index), FD(RelationData, rd_indam),
	FD(RelationData, rd_opfamily), FD(RelationData, rd_opcintype), FD(RelationData, rd_indoption),
	FD(RelationData, rd_indcollation), FD(IndexAmRoutine, amgettuple), FD(IndexAmRoutine, amsearcharray),
	FD(AggGenAgg, tbyval), FDS(AggGenAgg, tlen), FD(AggGenAgg, has_final), FDS(AggGenAgg, nfinal),
	FDS(AggGenAgg, ndirect), FD(AggGenAgg, tfc), FD(AggGenAgg, ffc), FD(AggGenAgg, cfc), FD(AggGenAgg, sfc),
	FD(AggGenAgg, dfc), FD(AggGenAgg, combinefn.fn_strict), FD(AggGenAgg, finalfn.fn_strict), FD(SiftAggGroup, spec),
	FDS(SiftAggGroup, nsets), FD(SiftAggGroup, off), FD(SiftAggGroup, set), FD(SiftStarDim, shape.kcls),
	FD(SiftStarDim, shape.null_safe), FD(SiftStarDim, shape.date_to_ts_mask),
	FD(SiftStarDim, shape.dim_date_to_ts_mask), FD(SiftStarDim, exact), FD(SiftStarDim, nexact),
	FD(SiftAggCol, jleaf), FD(ScopePlan, scan_spec), FD(ScopePlan, spec.relid), FD(ScopePlan, spec.is_table),
	FD(SiftColDef, name), FDS(SiftColDef, attno), FD(SiftColDef, kind), FD(SiftColDef, type), FD(SiftColDef, path),
	FDS(SiftColDef, parent), FD(ScopeSpec, relid), FD(ScanMemo, ctes), FD(ScanMemo, names), FD(ScanMemo, rels),
	FD(CteRead, body_copy_index), FD(ScopePlan, fact_tlist), FD(ScopePlan, scan_top), FDS(ScopePlan, spec.member_col),
	FDS(AggPlan, sch.natts), FD(AggPlan, dim_pexpr), FD(SiftAggSpec, part_is_table), FDS(SiftAggSpec, part_ncols),
	FD(SiftAggSpec, part_attno), FD(AttrMap, attnums), FD(SiftColDef, store), FD(SiftColDef, flags),
	FDS(SiftColDef, scale), FD(SiftAggRel, table), FD(SiftAggRel, reloid), FD(SiftAggRel, index), FD(SiftAggRel, ops),
	FD(SiftAggRel, numeric_paths), FD(SiftAggRel, int_casts), FD(ReturnSetInfo, setResult),
	FD(ReturnSetInfo, setDesc), FD(FunctionCallInfoBaseData, resultinfo), FD(SiftAggRecFn, desc),
	FD(SiftAggRecFn, vtype), FD(SiftAggRecFn, econtext), FD(SiftAggRecFn, slot), FD(SiftAggRecFn, rsinfo.setResult),
	FD(SiftAggCardQuery, q.preds), FD(SiftAggCardQuery, q.npreds), FDS(SiftAggCardQuery, q.lead_col),
	FD(SiftAggCardQuery, q.has_uncovered), FD(SiftAggCardQuery, preds), FD(SiftAggCardQuery, eq),
	FD(SiftAggCardQuery, rest), FD(SiftAggCardQuery, vals), FD(SiftAggCardQuery, nvals), FD(SiftAggCardQuery, cap),
	FD(SiftCardPred, vals), FD(SiftCardPred, nvals), FD(AggPlan, tab_att), FD(SiftAggSpec, derive),
	FDS(SiftAggInCol, scale), FD(RawStmt, stmt), FD(SiftColDef, lane), FD(SiftAggSplitQuals, machine),
	FDS(TupleDescData, natts), FDS(AggPlan, elem_ord_attno), FD(AggPlan, in_filter_case), FD(String, sval),
	FD(SiftStarLazy, iscan), FD(SiftStarLazy, range_iscan), FDS(SiftStarLazy, spec.ntb), FD(SiftAggFirstRow, ps),
	FD(SiftAggFirstRow, heap), FD(AggState, tmpcontext), FD(PlanState, instrument),
#if PG_VERSION_NUM >= 190000
	FD(NodeInstrumentation, ntuples), FD(NodeInstrumentation, nfiltered1), FD(NodeInstrumentation, nfiltered2),
	FD(NodeInstrumentation, nloops),
#else
	FD(Instrumentation, ntuples), FD(Instrumentation, nfiltered1), FD(Instrumentation, nfiltered2),
	FD(Instrumentation, nloops),
#endif
	FD(BitmapIndexScanState, biss_RelationDesc), FD(BitmapAndState, bitmapplans), FDS(BitmapAndState, nplans),
	FD(BitmapOrState, bitmapplans), FDS(BitmapOrState, nplans), FD(SiftBatchSel, n_active),
	FD(SiftBatchSel, all_active), FD(SiftAggFuseArm, key_set.span), FD(ScopeTopkDim, quals), FDS(SiftAggSpec, nord),
	FD(SiftAggScanArm, gate), FD(SiftAggSpec, exec), FD(SiftAggExec, ps), FD(PlanState, state),
	FD(EState, es_query_cxt), FD(EState, es_param_list_info), FD(EState, es_range_table),
	FD(ExprContext, ecxt_per_tuple_memory), FD(ExprContext, ecxt_scantuple), FD(ExprContext, ecxt_innertuple),
	FD(ExprContext, ecxt_param_list_info), FD(SiftArrQuery, kind), FD(SiftArrQuery, has_null), FD(SiftArrQuery, n),
	FD(SiftArrQuery, seen), FD(SiftPar, sh), FD(SiftPar, area), FD(SiftIndexState, dir),
	FDS(ParallelContext, nworkers), FD(ParallelContext, seg), FD(SiftAggParShape, prefix_bytes),
	FD(SiftAggParShape, leader_bytes), FD(SiftAggParShape, shared_bytes), FD(SiftAggParShape, mem_budget),
	FD(SiftAggParOwner, grant), FD(SiftAggParOwner, launch), FD(SiftAggParDsmHdr, magic),
	FD(SiftAggParDsmHdr, seg_handle), FD(SiftAggParDsmHdr, escalated), FD(SiftAggScanStats, rows),
	FD(SiftAggScanStats, heap_vet_rows), FD(SiftHybridRun, stats.bridge_tids), FD(SiftHybridRun, stats.rows_emitted),
	FD(SiftHybridStore, host), FD(SiftHybridStore, hot_chains), FD(SiftHybridStore, exact_quals),
	FD(SiftHybridStore, arg), FD(SiftHybridStore, scan_quals), FD(SiftHybridStore, scan_bridge),
	FD(EState, es_query_dsa), FD(EState, es_snapshot), FDS(SiftAggSpec, naggs), FD(SiftAggSpec, groups_est),
	FD(SiftVec, data), FD(SiftVec, all_valid), FD(SiftVec, valid), FD(SiftBatchSel, n_raw), FD(SiftBatchSel, mask),
	FD(SiftStarDim, arena), FD(SiftStarDim, col), FD(SiftStarDim, len), FD(SiftStarPush, kind),
	FD(SiftStarPush, nkeys), FDS(SiftStarPush, lo), FDS(SiftStarPush, hi), FD(SiftStarPush, keys),
	FD(SiftStarPush, rows), FD(SiftStarLazy, tb_ssup), FD(SiftStarLazy, rd.pay), FD(AggGen, spec), FD(AggGen, cx),
	FD(AggGen, as), FD(AggGen, tmp), FD(AggGen, agg), FD(AggGen, sorted), FDS(AggGenAgg, j), FD(AggGenAgg, spec),
	FD(AggGenAgg, ref), FDS(AggGenAgg, nargs), FDS(AggGenAgg, ntrans), FD(AggGenAgg, arg), FD(AggGenAgg, hyp),
	FD(AggGenAgg, sorted), FD(AggGenAgg, pertrans.aggref), FD(AggGenAgg, peragg.aggref), FD(AggGenAgg, transfn),
	FD(AggGenAgg, finalfn), FD(AggGenAgg, combinefn), FD(AggGenAgg, serialfn), FD(AggGenAgg, deserialfn),
	FD(AggGenAgg, transtype), FD(AggGenAgg, initnull), FD(AggGenAgg, transfn.fn_strict), FD(AggGenAgg, has_combine),
	FD(AggGenAgg, rbyval), FDS(AggGenAgg, rlen), FD(AggGenAgg, strict), FD(AggGenArg, varies), FD(AggGenArg, typid),
	FD(SiftAggSpec, agg), FD(AggAcc, v0), FDS(AggAcc, n), FDA(FunctionCallInfoBaseData, args), FD(SiftAggRecFn, vio),
	FD(SiftAggRecFn, vin), FD(SiftAggRecFn, vfn), FD(SiftAggRecFn, empty_path), FD(SiftAggRecFn, flinfo),
	FD(SiftAggRecFn, rsinfo), FD(SiftVec, type), FD(SiftVec, nan), FD(SiftAggSpec, exec),
	FD(ScanState, ss_currentRelation), FD(PlanState, plan), FD(PlanState, initPlan), FD(PlanState, subPlan),
	FD(Plan, initPlan), FD(ExplainState, deparse_cxt), FDS(SiftAggRecFn, ncols), FDS(SiftAggRecFn, ord_slot),
	FDS(SiftAggRecFn, kind_slot), FD(SiftAggRecFn, ord), FD(SiftAggRecFn, type), FD(SiftAggRecFn, typlen),
	FD(SiftAggRecFn, typbyval), FD(SiftAggRecFn, present), FD(SiftAggRecFn, fn), FD(SiftAggRecFn, vread),
	FD(SiftAggRecFn, member), FD(SiftAggRecFn, mkey), FD(SiftAggRecFn, mkeylen), FD(SiftAggRecFn, has_late),
	FD(SiftAggRecFn, need_val), FD(SiftAggRecFn, jb), FD(SiftAggRecFn, jit), FD(SiftAggRecFn, jrem),
	FD(SiftAggRecFn, elem_jbv), FD(SiftAggRecFn, val), FD(SiftAggRecFn, val_null), FD(SiftAggRecFn, key),
	FD(EState, es_rteperminfos), FD(RTEPermissionInfo, checkAsUser), FD(SortSupportData, ssup_cxt),
	FD(SortSupportData, ssup_collation), FD(SortSupportData, ssup_nulls_first), FD(SiftStarLazy, qual),
	FD(SiftStarLazy, memo_cap), FD(SiftStarLazy, memo), FD(SiftStarLazy, memo_arena_cap),
	FD(SiftStarLazy, memo_arena), FD(SiftStarLazy, rd.shape), FD(SiftStarLazy, rd.key), FD(StarCell, cls),
	FD(StarCell, native), FD(SiftStarRow, pay_i), FD(SiftStarRow, pay_p), FD(SiftStarRow, pay_len),
	FD(SiftStarRow, pay_null), FD(SiftHybridBatch, tid), FD(SiftHybridBatch, cols), FD(SiftHybridBatch, score),
	FD(SiftHybridBatch, n), FD(SiftHybridBatch, vm_trusted), FD(SiftHybridBatch, vm_arg), FD(SiftColRel, first),
	FD(SiftColDef, lanes), FD(SiftAggParDsmHdr, mem_budget), FD(SiftAggParDsmHdr, coord_off),
	FD(SiftAggParEngine, scan_morsel), FD(SiftAggParEngine, scan_unmatched), FD(PlannerGlobal, boundParams),
	FD(Query, rteperminfos), FD(RangeTblEntry, relkind), FD(RangeTblEntry, rellockmode), FD(RangeTblEntry, inFromCl),
	FD(PlannerInfo, parse), FD(PlannerInfo, glob), FD(PlannerInfo, query_level), FD(PlannerInfo, planner_cxt),
	FDS(PlannerInfo, wt_param_id), FD(PlannerInfo, join_domains), FD(RelationData, rd_id), FD(SiftAggFirstRow, qual),
	FD(SiftAggCol, jtype), FD(SiftAggCol, jint), FDS(SiftAggCol, slot), FD(SiftAggSpec, key),
	FD(SiftAggBudget, total), FD(SiftAggBudget, reserved), FD(SiftBytes, len), FD(SiftCardStatsView, cols),
	FD(SiftCardStatsView, ensure_col), FD(HashPath, jpath.jointype), FD(HashPath, jpath.path.parallel_aware),
	FD(HashPath, jpath.outerjoinpath), FD(HashPath, jpath.innerjoinpath), FD(MergePath, outersortkeys),
#if PG_VERSION_NUM >= 180000
	FDS(Plan, disabled_nodes),
#else
	FD0,
#endif
	FD(SiftStarShape, sparse), FD(SiftStarShape, mode), FDS(SiftStarShape, nkeys), FD(SiftStarShape, kcls),
	FD(SiftStarShape, null_safe), FD(SiftStarShape, date_to_ts_mask), FD(SiftStarShape, dim_date_to_ts_mask),
	FD(SiftStarDim, bytes), FD(SiftStarDim, peak_bytes), FD(SiftScopeOps, upper_paths), FD(SiftScopeOps, topk_paths),
	FD(SiftOrderOps, walk_rows),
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
typedef struct ApTagCodes {
	uint8		ast;
	uint8		plan;
	uint8		path;
} ApTagCodes;

static const ApTagCodes ap_tags[] = {
	AP_AST_TAGS(AP_AST_SLOT)
	AP_PLAN_TAGS(AP_PLAN_SLOT)
	AP_PATH_TAGS(AP_PATH_SLOT)
};

typedef struct ApLayout {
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

/* `pl_cte_tree::WalkCtrl`: what the Rust visitor of a deep walk answers per node. */
enum { AP_WALK_RECURSE, AP_WALK_SKIP, AP_WALK_STOP };
extern const uint8 sift_pg_rewrite_codes[1024];
typedef struct ApDeepWalk {
	uint32		(*visit) (Node *, void *);
	void	   *ctx;
	bool		skip_const_list;
	bool		in_try;
	uint64		target;
	SiftErrBuf *err;
	SiftStatus	st;
} ApDeepWalk;

static bool ap_deep_walk_fast(Node *n, ApDeepWalk *w, int depth);

static bool
ap_deep_walk_cb(Node *n, ApDeepWalk *w)
{
	return ap_deep_walk_fast(n, w, 0);
}

static bool
ap_deep_walk_guarded(Node *n, ApDeepWalk *w)
{
	SiftStatus	st = SIFT_STATUS_OK;
	bool		hit = false;

	if (w->in_try)
	{
		CHECK_FOR_INTERRUPTS();
		check_stack_depth();
		return expression_tree_walker(n, ap_deep_walk_cb, w);
	}
	w->in_try = true;
	SIFT_HOST_TRY(w->err, st)
	{
		CHECK_FOR_INTERRUPTS();
		check_stack_depth();
		hit = expression_tree_walker(n, ap_deep_walk_cb, w);
	}
	SIFT_HOST_CATCH();
	w->in_try = false;
	if (st != SIFT_STATUS_OK)
	{
		w->st = st;
		return true;
	}
	return hit;
}

static inline bool
ap_deep_walk_list(List *args, ApDeepWalk *w, int depth)
{
	foreach_ptr(Node, item, args)
	{
		if (ap_deep_walk_fast(item, w, depth))
			return true;
	}
	return false;
}

static bool
ap_deep_walk_fast(Node *n, ApDeepWalk *w, int depth)
{
	uint32		ctrl;
	NodeTag		tag;
	List	   *args;

	if (n == NULL || w->st != SIFT_STATUS_OK)
		return false;
	tag = nodeTag(n);
	if (unlikely(tag == T_ArrayExpr) && w->skip_const_list && sift_const_list(n))
		return false;
	if (!w->target || tag == T_Query || tag == T_RangeTblEntry ||
		((unsigned) tag < lengthof(sift_pg_rewrite_codes) && sift_pg_rewrite_codes[tag] == w->target))
	{
		ctrl = w->visit(n, w->ctx);
		if (ctrl != AP_WALK_RECURSE)
			return ctrl == AP_WALK_STOP;
	}
	if (tag == T_RangeTblEntry)
		return false;
	if (unlikely(depth > 64 || InterruptPending))
		return ap_deep_walk_guarded(n, w);
	switch (tag)
	{
		case T_Var:
		case T_Const:
		case T_Param:
		case T_RangeTblRef:
		case T_SortGroupClause:
		case T_CaseTestExpr:
		case T_CoerceToDomainValue:
		case T_SetToDefault:
		case T_CurrentOfExpr:
		case T_SQLValueFunction:
		case T_NextValueExpr:
			return false;
		case T_TargetEntry:
			return ap_deep_walk_fast((Node *) ((TargetEntry *) n)->expr, w, depth + 1);
		case T_RelabelType:
			return ap_deep_walk_fast((Node *) ((RelabelType *) n)->arg, w, depth + 1);
		case T_NullTest:
			return ap_deep_walk_fast((Node *) ((NullTest *) n)->arg, w, depth + 1);
		case T_BooleanTest:
			return ap_deep_walk_fast((Node *) ((BooleanTest *) n)->arg, w, depth + 1);
		case T_CoerceViaIO:
			return ap_deep_walk_fast((Node *) ((CoerceViaIO *) n)->arg, w, depth + 1);
		case T_FieldSelect:
			return ap_deep_walk_fast((Node *) ((FieldSelect *) n)->arg, w, depth + 1);
		case T_CollateExpr:
			return ap_deep_walk_fast((Node *) ((CollateExpr *) n)->arg, w, depth + 1);
		case T_CoerceToDomain:
			return ap_deep_walk_fast((Node *) ((CoerceToDomain *) n)->arg, w, depth + 1);
		case T_PlaceHolderVar:
			return ap_deep_walk_fast((Node *) ((PlaceHolderVar *) n)->phexpr, w, depth + 1);
		case T_RestrictInfo:
			return ap_deep_walk_fast((Node *) ((RestrictInfo *) n)->clause, w, depth + 1);
		case T_List:
			args = (List *) n;
			break;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			args = ((OpExpr *) n)->args;
			break;
		case T_FuncExpr:
			args = ((FuncExpr *) n)->args;
			break;
		case T_BoolExpr:
			args = ((BoolExpr *) n)->args;
			break;
		case T_ScalarArrayOpExpr:
			args = ((ScalarArrayOpExpr *) n)->args;
			break;
		case T_CoalesceExpr:
			args = ((CoalesceExpr *) n)->args;
			break;
		case T_MinMaxExpr:
			args = ((MinMaxExpr *) n)->args;
			break;
		case T_RowExpr:
			args = ((RowExpr *) n)->args;
			break;
		case T_GroupingFunc:
			args = ((GroupingFunc *) n)->args;
			break;
		case T_ArrayExpr:
			args = ((ArrayExpr *) n)->elements;
			break;
		case T_Aggref:
			return ap_deep_walk_list(((Aggref *) n)->aggdirectargs, w, depth + 1) ||
				ap_deep_walk_list(((Aggref *) n)->args, w, depth + 1) ||
				ap_deep_walk_list(((Aggref *) n)->aggorder, w, depth + 1) ||
				ap_deep_walk_list(((Aggref *) n)->aggdistinct, w, depth + 1) ||
				ap_deep_walk_fast((Node *) ((Aggref *) n)->aggfilter, w, depth + 1);
		case T_WindowFunc:
			return ap_deep_walk_list(((WindowFunc *) n)->args, w, depth + 1) ||
				ap_deep_walk_fast((Node *) ((WindowFunc *) n)->aggfilter, w, depth + 1);
		case T_FromExpr:
			return ap_deep_walk_list(((FromExpr *) n)->fromlist, w, depth + 1) ||
				ap_deep_walk_fast(((FromExpr *) n)->quals, w, depth + 1);
		case T_JoinExpr:
			return ap_deep_walk_fast(((JoinExpr *) n)->larg, w, depth + 1) ||
				ap_deep_walk_fast(((JoinExpr *) n)->rarg, w, depth + 1) ||
				ap_deep_walk_fast(((JoinExpr *) n)->quals, w, depth + 1);
		case T_SubLink:
			return ap_deep_walk_fast(((SubLink *) n)->testexpr, w, depth + 1) ||
				ap_deep_walk_fast(((SubLink *) n)->subselect, w, depth + 1);
		case T_CaseWhen:
			return ap_deep_walk_fast((Node *) ((CaseWhen *) n)->expr, w, depth + 1) ||
				ap_deep_walk_fast((Node *) ((CaseWhen *) n)->result, w, depth + 1);
		case T_CaseExpr:
			return ap_deep_walk_fast((Node *) ((CaseExpr *) n)->arg, w, depth + 1) ||
				ap_deep_walk_list(((CaseExpr *) n)->args, w, depth + 1) ||
				ap_deep_walk_fast((Node *) ((CaseExpr *) n)->defresult, w, depth + 1);
		default:
			return ap_deep_walk_guarded(n, w);
	}
	return ap_deep_walk_list(args, w, depth + 1);
}

SiftStatus
sift_ap_deep_expr_children(Node *node, void *callback, void *context, bool skip, uint64 target, uint64 *out, SiftErrBuf *err)
{
	ApDeepWalk	w = {(uint32 (*) (Node *, void *)) callback, context, skip, false, target, err, SIFT_STATUS_OK};

	if (node == NULL) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	*out = ap_deep_walk_guarded(node, &w);
	return w.st;
}

SiftStatus
sift_ap_deep_query(Query *node, void *callback, void *context, bool skip, uint64 target, int flags, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;
	ApDeepWalk	w = {(uint32 (*) (Node *, void *)) callback, context, skip, true, target, err, SIFT_STATUS_OK};

	if (node == NULL) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = query_tree_walker(node, ap_deep_walk_cb, &w, flags);
	}
	SIFT_HOST_CATCH();
	return st != SIFT_STATUS_OK ? st : w.st;
}
SiftStatus sift_ap_append(List *list, void *item, List **out, SiftErrBuf *err) {
	SiftStatus st;

	if (list == NIL)
	{
		List	   *nl = (List *) sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL,
												  offsetof(List, initial_elements) + 8 * sizeof(ListCell),
												  0, false, err);

		if (likely(nl != NULL))
		{
			nl->type = T_List;
			nl->length = 1;
			nl->max_length = 8;
			nl->elements = nl->initial_elements;
			nl->elements[0].ptr_value = item;
			*out = nl;
			return SIFT_STATUS_OK;
		}
	}
	else if (list->type == T_List && list->length < list->max_length)
	{
		list->elements[list->length++].ptr_value = item;
		*out = list;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = lappend(list, item);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_append_int(List *list, int64 index, List **out, SiftErrBuf *err) {
	SiftStatus st;

	if (list != NIL && list->type == T_IntList && list->length < list->max_length) {
		list->elements[list->length++].int_value = (int) index;
		*out = list;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = lappend_int(list, (int) index);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_append_oid(List *list, uint64 oid, List **out, SiftErrBuf *err) {
	SiftStatus st;

	if (list != NIL && list->type == T_OidList && list->length < list->max_length) {
		list->elements[list->length++].oid_value = (Oid) oid;
		*out = list;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = lappend_oid(list, (Oid) oid);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_list_member(List *list, void *item, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;

	if (list == NIL) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (list->type == T_List) {
		bool	need_equal = false;
		NodeTag want = item != NULL ? nodeTag(item) : T_Invalid;

		foreach_ptr(Node, elem, list)
		{
			if (elem == item) {
				*out = 1;
				return SIFT_STATUS_OK;
			}
			if (elem != NULL && item != NULL && nodeTag(elem) == want)
				need_equal = true;
		}
		if (!need_equal) {
			*out = 0;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_member(list, item);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_bms_add_member(Bitmapset *set, int64 member, Bitmapset **out, SiftErrBuf *err) {
	SiftStatus st;
	int		   x = (int) member;

	if (set != NULL && x >= 0) {
		int wordnum = x / BITS_PER_BITMAPWORD;

		if (wordnum < set->nwords) {
			set->words[wordnum] |= ((bitmapword) 1 << (x % BITS_PER_BITMAPWORD));
			*out = set;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = bms_add_member(set, x);
	}
	SIFT_HOST_CATCH();
	return st;
}
bool sift_ap_stack_ok(void) { return likely(!InterruptPending && !stack_is_too_deep()); }

static inline Datum pgexpr_input(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull) {
	if (v->nan || typid == NUMERICOID)
		return sift_agg_vec_datum(v, r, typid, scale, isnull);
	*isnull = !is_valid(v, r);
	if (*isnull)
		return (Datum)0;
	switch (v->type) {
		case SVEC_DATUM:
			return ((const Datum *)v->data)[r];
		case SVEC_BOOL:
		case SVEC_I32:
		case SVEC_I64:
		{
			int64 x = sift_vec_int(v, r);

			if (typid == INT2OID)
				return (Datum)(uint16)x;
			if (typid == INT4OID || typid == DATEOID)
				return (Datum)(uint32)x;
			return typid == BOOLOID ? BoolGetDatum(x != 0) : (Datum)x;
		}
		case SVEC_F64:
		{
			double x = ((const double *)v->data)[r];

			return typid == FLOAT4OID ? sift_f4_datum(x) : Float8GetDatum(x);
		}
		case SVEC_STRVIEW:
		case SVEC_DICT32:
		{
			const uint8 *bytes;
			uint32 len;

			sift_rs_rows_text_at(v, r, &bytes, &len);
			return PointerGetDatum(cstring_to_text_with_len((const char *)bytes, (int)len));
		}
		default:
			return sift_agg_vec_datum(v, r, typid, scale, isnull);
	}
}

SiftStatus
sift_pgexpr_eval_mask(SiftAggPgExpr *x, const SiftVec *const *inputs,
					  MemoryContext result, const uint64 *mask, int first, int nw, SiftErrBuf *err)
{
	SiftStatus	st;
	ExprContext *ec = x->econtext;
	TupleTableSlot *slot = x->slot;
	MemoryContext caller = CurrentMemoryContext;

	SIFT_HOST_TRY(err, st)
	{
		for (int w = 0; w < nw; w++) {
			for (uint64 bits = mask[w]; bits; bits &= bits - 1) {
				uint16		r = first + w * 64 + pg_rightmost_one_pos64(bits);
				Datum		value;

				MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
				ExecClearTuple(slot);
				for (int i = 0; i < x->nin; i++)
					slot->tts_values[i] = pgexpr_input(inputs[i], r, x->in[i].typid,
															 x->in[i].scale, &slot->tts_isnull[i]);
				ExecStoreVirtualTuple(slot);
				value = ExecEvalExpr(x->state, ec, &x->isnull[r]);
				if (!x->eval_byval && !x->isnull[r]) {
					MemoryContextSwitchTo(result);
					value = datumCopy(value, false, x->eval_typlen);
				}
				x->vals[r] = value;
				MemoryContextSwitchTo(caller);
				ResetExprContext(ec);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
