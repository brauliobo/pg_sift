/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "access/detoast.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "funcapi.h"
#include "libpq/pqformat.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "storage/proc.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/accumulator.h"
#include "agg/gen/gen.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
#include "core/sift.h"
#include <math.h>
#include "catalog/pg_proc_d.h"
#include "parser/scansup.h"
#include "utils/datetime.h"
#include "utils/rangetypes.h"

/* check-memory: allow-allocs statement-scoped leaf primitives only */

static inline void sift_agg_spec_free(SiftAggSpec *spec) {
	if (spec == NULL)
		return;
	if (spec->ext != NULL)
		pfree(spec->ext);
	if (spec->route != NULL)
		sift_agg_scope_route_free(spec->route);
	pfree(spec);
}
static inline Node *sift_vn_rewrite_aggs(Node *expr) { return sift_vn_rewrite_aggs_opts(expr, true); }
static inline List * sift_agg_arg_list(Expr *expr) { return list_make1(makeTargetEntry(expr, 1, NULL, false)); }

SiftStatus sift_ca_plan(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, void **arg7, int32 *index0, void *input_p1) {
	const Plan *p = (const Plan *)(*arg0);
	((*arg0) = NULL, (*arg1) = p->extParam, (*arg2) = p->lefttree, (*arg3) = p->righttree,
	 (*arg4) = p->targetlist, (*arg5) = p->qual, (*arg6) = p->initPlan,
	 (*arg7) = (IsA(p, Append) || IsA(p, MergeAppend))
				   ? (void *)sift_pg_append_part_prune((const PlannedStmt *)input_p1, p)
				   : p->allParam,
	 (*index0) = (int32)nodeTag(p), (*flag0) = !bms_is_empty(p->extParam),
	 (*flag1) = agg_node_quiet((Node *)p->targetlist),
	 (*flag2) = IsA(p, Append)
					? SIFT_APPEND_HAS_PART_PRUNE((const Append *)p)
					: IsA(p, MergeAppend) && SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *)p),
	 (*flag3) = IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Gather) || IsA(p, GatherMerge));
	return SIFT_STATUS_OK;
}
static uint32 plan_kind(const Plan *plan) {
	switch (nodeTag(plan)) {
		case T_Result:
			return 1;
		case T_HashJoin:
			return 2;
		case T_MergeJoin:
			return 3;
		case T_NestLoop:
			return 4;
		case T_IndexScan:
		case T_IndexOnlyScan:
		case T_BitmapIndexScan:
		case T_BitmapHeapScan:
		case T_TidScan:
		case T_TidRangeScan:
		case T_SeqScan:
		case T_FunctionScan:
		case T_ValuesScan:
			return 5;
		case T_BitmapAnd:
		case T_BitmapOr:
			return 6;
		case T_Limit:
			return 7;
		case T_WindowAgg:
		case T_Sort:
		case T_IncrementalSort:
		case T_Unique:
		case T_GatherMerge:
		case T_Hash:
		case T_Memoize:
			return 8;
		case T_Agg:
			return 9;
		case T_Group:
		case T_SetOp:
		case T_RecursiveUnion:
			return 10;
		case T_SubqueryScan:
			return 11;
		case T_CteScan:
			return 12;
		case T_Append:
			return 13;
		case T_MergeAppend:
			return 14;
		case T_CustomScan:
			return 15;
		case T_Material:
			return 16;
		case T_Gather:
		case T_NamedTuplestoreScan:
		case T_WorkTableScan:
			return 17;
		case T_TableFuncScan:
		case T_SampleScan:
			return 18;
		default:
			return 0;
	}
}

SiftStatus
sift_ca_join(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, void **arg0, void **arg1,
			 void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, int32 *index0, int32 *index1,
			 uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const Plan *p = (const Plan *)(*arg0);
		((*arg0) = NULL, (*arg1) = NULL,
		 (*arg2) = IsA(p, Result) ? (void *)((const Result *)p)->resconstantqual
				   : (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop))
					   ? (void *)((const Join *)p)->joinqual
				   : IsA(p, IndexScan)		 ? (void *)((const IndexScan *)p)->indexqual
				   : IsA(p, IndexOnlyScan)	 ? (void *)((const IndexOnlyScan *)p)->indexqual
				   : IsA(p, BitmapIndexScan) ? (void *)((const BitmapIndexScan *)p)->indexqual
				   : IsA(p, BitmapHeapScan)	 ? (void *)((const BitmapHeapScan *)p)->bitmapqualorig
				   : IsA(p, TidScan)		 ? (void *)((const TidScan *)p)->tidquals
				   : IsA(p, TidRangeScan)	 ? (void *)((const TidRangeScan *)p)->tidrangequals
				   : IsA(p, FunctionScan)	 ? (void *)((const FunctionScan *)p)->functions
				   : IsA(p, ValuesScan)		 ? (void *)((const ValuesScan *)p)->values_lists
				   : IsA(p, Hash)			 ? (void *)((const Hash *)p)->hashkeys
				   : IsA(p, TableFuncScan)	 ? (void *)((const TableFuncScan *)p)->tablefunc
				   : IsA(p, SampleScan)		 ? (void *)((const SampleScan *)p)->tablesample
				   : IsA(p, Limit)			 ? (void *)((const Limit *)p)->limitCount
				   : IsA(p, WindowAgg)		 ? (void *)((const WindowAgg *)p)->startOffset
				   : IsA(p, Memoize)		 ? (void *)((const Memoize *)p)->param_exprs
				   : IsA(p, CustomScan)		 ? (void *)((const CustomScan *)p)->custom_exprs
											 : NULL,
		 (*arg3) = IsA(p, HashJoin)			 ? (void *)((const HashJoin *)p)->hashclauses
				   : IsA(p, MergeJoin)		 ? (void *)((const MergeJoin *)p)->mergeclauses
				   : IsA(p, NestLoop)		 ? (void *)((const NestLoop *)p)->nestParams
				   : IsA(p, IndexScan)		 ? (void *)((const IndexScan *)p)->indexqualorig
				   : IsA(p, IndexOnlyScan)	 ? (void *)((const IndexOnlyScan *)p)->recheckqual
				   : IsA(p, BitmapIndexScan) ? (void *)((const BitmapIndexScan *)p)->indexqualorig
				   : IsA(p, Limit)			 ? (void *)((const Limit *)p)->limitOffset
				   : IsA(p, WindowAgg)		 ? (void *)((const WindowAgg *)p)->endOffset
				   : IsA(p, Memoize)		 ? (void *)((const Memoize *)p)->hashOperators
				   : IsA(p, CustomScan)		 ? (void *)((const CustomScan *)p)->custom_private
											 : NULL,
		 (*arg4) = IsA(p, HashJoin)		   ? (void *)((const HashJoin *)p)->hashkeys
				   : IsA(p, IndexScan)	   ? (void *)((const IndexScan *)p)->indexorderby
				   : IsA(p, IndexOnlyScan) ? (void *)((const IndexOnlyScan *)p)->indexorderby
				   : IsA(p, WindowAgg)	   ? (void *)((const WindowAgg *)p)->runCondition
				   : IsA(p, CustomScan)	   ? (void *)((const CustomScan *)p)->custom_scan_tlist
										   : NULL,
		 (*arg5) = IsA(p, IndexScan)	   ? (void *)((const IndexScan *)p)->indexorderbyorig
				   : IsA(p, IndexOnlyScan) ? (void *)((const IndexOnlyScan *)p)->indextlist
										   : NULL,
		 (*arg6) = IsA(p, IndexScan)	  ? (void *)((const IndexScan *)p)->indexorderbyops
				   : IsA(p, BitmapAnd)	  ? (void *)((const BitmapAnd *)p)->bitmapplans
				   : IsA(p, BitmapOr)	  ? (void *)((const BitmapOr *)p)->bitmapplans
				   : IsA(p, Agg)		  ? (void *)((const Agg *)p)->chain
				   : IsA(p, SubqueryScan) ? (void *)((const SubqueryScan *)p)->subplan
				   : IsA(p, Append)		  ? (void *)((const Append *)p)->appendplans
				   : IsA(p, MergeAppend)  ? (void *)((const MergeAppend *)p)->mergeplans
				   : IsA(p, CustomScan)	  ? (void *)((const CustomScan *)p)->custom_plans
										  : NULL,
		 (*oid0) = 0,
		 (*oid1) = IsA(p, IndexScan)		 ? ((const IndexScan *)p)->indexid
				   : IsA(p, IndexOnlyScan)	 ? ((const IndexOnlyScan *)p)->indexid
				   : IsA(p, BitmapIndexScan) ? ((const BitmapIndexScan *)p)->indexid
											 : InvalidOid,
		 (*oid2) = (IsA(p, IndexScan) || IsA(p, IndexOnlyScan) || IsA(p, BitmapIndexScan) ||
					IsA(p, BitmapHeapScan) || IsA(p, TidScan) || IsA(p, TidRangeScan) || IsA(p, SeqScan) ||
					IsA(p, CustomScan))
					   ? ((const Scan *)p)->scanrelid
					   : 0,
		 (*oid3) = plan_kind(p),
		 (*oid4) = IsA(p, Hash)		   ? 1U
				   : IsA(p, WindowAgg) ? 2U
				   : IsA(p, Sort)	   ? 3U
				   : IsA(p, Memoize)   ? 4U
				   : IsA(p, CustomScan) &&
						 ((const CustomScan *)p)->methods == &sift_agg_scope_union_semi_probe_methods
					   ? 5U
									   : 0U,
		 (*index0) = 0,
		 (*index1) = (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop))
						 ? (int32)((const Join *)p)->jointype
					 : IsA(p, Limit)   ? (int32)((const Limit *)p)->limitOption
					 : IsA(p, Memoize) ? ((const Memoize *)p)->numKeys
					 : IsA(p, CteScan) ? ((const CteScan *)p)->ctePlanId
									   : 0,
		 (*flag0) = IsA(p, Limit)
						? ((((const Limit *)p)->limitCount &&
							!agg_int_const_in(((const Limit *)p)->limitCount, 0, PG_INT64_MAX, true)) ||
						   (((const Limit *)p)->limitOffset &&
							!agg_int_const_in(((const Limit *)p)->limitOffset, 0, PG_INT64_MAX, true)))
					: IsA(p, WindowAgg) ? (agg_window_frame_raises(((const WindowAgg *)p)->frameOptions,
																   ((const WindowAgg *)p)->startOffset,
																   ((const WindowAgg *)p)->endOffset) ||
										   OidIsValid(((const WindowAgg *)p)->startInRangeFunc) ||
										   OidIsValid(((const WindowAgg *)p)->endInRangeFunc))
										: IsA(p, CustomScan) && sift_has_agg_spec((const CustomScan *)p),
		 (*flag1) = IsA(p, WindowAgg)
						? (!agg_node_quiet((Node *)((const WindowAgg *)p)->runCondition) ||
						   agg_node_has_param((Node *)((const WindowAgg *)p)->runCondition))
						: IsA(p, CustomScan) &&
							  sift_agg_packed_has_volatile((Node *)((const CustomScan *)p)->custom_private),
		 (*flag2) = IsA(p, CustomScan) && ((const CustomScan *)p)->methods == &sift_agg_plan_methods,
		 (*flag3) = IsA(p, CustomScan) && ((const CustomScan *)p)->methods &&
					((const CustomScan *)p)->methods->CustomName &&
					strcmp(((const CustomScan *)p)->methods->CustomName, "Sift Two-Level Aggregate") == 0,
		 (*flag4) = IsA(p, CustomScan) && ((const CustomScan *)p)->methods == &sift_agg_first_plan_methods);
	}
	SIFT_HOST_CATCH();
	return status;
}
static SiftStatus ca_order_columns(void **cols, void **ops, int32 *count, AttrNumber *keys, Oid *operators, int n) {
	*cols = keys;
	*ops = operators;
	*count = n;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_ordering(void **arg0, void **arg1, void **arg2, void **arg3, int32 *index0, bool input_b0) {
	const Plan *p = (const Plan *)(*arg0);
	*arg0 = NULL;
	*arg3 = NULL;
	switch (nodeTag(p)) {
	case T_Sort:
	case T_IncrementalSort:
	{
		const Sort *key = (const Sort *)p;
		return ca_order_columns(arg1, arg2, index0, key->sortColIdx, key->sortOperators, key->numCols);
	}
	case T_Unique:
	{
		const Unique *key = (const Unique *)p;
		*arg3 = key->uniqCollations;
		return ca_order_columns(arg1, arg2, index0, key->uniqColIdx, key->uniqOperators, key->numCols);
	}
#define ORDER_COLUMNS(type, prefix, count)                                                                   \
	case T_##type:                                                                                           \
	{                                                                                                        \
		const type *key = (const type *)p;                                                                   \
		return ca_order_columns(arg1, arg2, index0, key->prefix##ColIdx, key->prefix##Operators,             \
								key->count);                                                                 \
	}
		ORDER_COLUMNS(GatherMerge, sort, numCols)
		ORDER_COLUMNS(MergeAppend, sort, numCols)
		ORDER_COLUMNS(Agg, grp, numCols)
		ORDER_COLUMNS(Group, grp, numCols)
		ORDER_COLUMNS(RecursiveUnion, dup, numCols)
		ORDER_COLUMNS(Limit, uniq, uniqNumCols)
#undef ORDER_COLUMNS
	case T_SetOp:
	{
		const SetOp *key = (const SetOp *)p;
		return ca_order_columns(arg1, arg2, index0, SIFT_SETOP_COL_IDX(key), SIFT_SETOP_OPERATORS(key),
								key->numCols);
	}
	case T_WindowAgg:
	{
		const WindowAgg *key = (const WindowAgg *)p;
		return ca_order_columns(arg1, arg2, index0, input_b0 ? key->ordColIdx : key->partColIdx,
								input_b0 ? key->ordOperators : key->partOperators,
								input_b0 ? key->ordNumCols : key->partNumCols);
	}
	default:
		return ca_order_columns(arg1, arg2, index0, NULL, NULL, 0);
	}
}
SiftStatus sift_ca_target(bool *flag0, const Plan *arg0, int32 index1, uint32 *oid0, uint32 *oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Plan *p = (const Plan *)arg0;
		const TargetEntry *tle = get_tle_by_resno(p->targetlist, (AttrNumber)index1);
		((*oid0) = 0, (*oid1) = tle ? exprType((const Node *)tle->expr) : InvalidOid, (*flag0) = tle != NULL);
	); }

SiftStatus sift_ca_statement(bool *flag0, bool *flag1, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, void **arg5, void **arg6, int32 *index0, uint32 oid1) {
	const PlannedStmt *pl = (const PlannedStmt *)(*arg0);
	const RangeTblEntry *rte = oid1 > 0 ? rt_fetch(oid1, pl->rtable) : NULL;
	const SubPlan *sp = oid1 == 0 ? (const SubPlan *)(*arg1) : NULL;
	((*arg0) = NULL, (*arg1) = NULL, (*arg2) = pl ? pl->subplans : NIL,
	 (*arg3) = pl ? pl->appendRelations : NIL, (*arg4) = sp ? sp->args : NIL,
	 (*arg5) = sp ? sp->testexpr : NULL, (*arg6) = pl ? pl->planTree : NULL, (*index0) = sp ? sp->plan_id : 0,
	 (*flag0) = rte ? (agg_rte_raises_itself(rte) || rte->relkind == RELKIND_FOREIGN_TABLE ||
					   (rte->inh && has_subclass(rte->relid)))
					: sp && (sp->subLinkType == CTE_SUBLINK || sp->subLinkType == EXISTS_SUBLINK ||
							 sp->subLinkType == ANY_SUBLINK || sp->subLinkType == ALL_SUBLINK),
	 (*flag1) = sp && sp->useHashTable);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_append(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2, int32 *index0, uint32 *oid0, uint32 *oid1, uint32 *oid2, void *input_p0, void *input_p3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((*flag0))
			((*oid0) = 0, (*oid1) = ((const AppendRelInfo *)input_p0)->child_relid,
			 (*oid2) = ((const AppendRelInfo *)input_p0)->parent_reloid);
		else if ((*flag1)) {
			if ((*arg2)) {
				foreach_ptr (SiftAggFuseArm, ar, sift_agg_fuse_reg((EState *)(*arg0))->arms)
					if (ar->owner && ((const PlanState *)ar->owner)->plan == (*arg2))
						(*flag2) = true, (*oid2) = ar->raise_mask;
			}
			else
				((*arg0) = NULL, (*arg1) = NULL,
				 (*arg2) = input_p3 ? (void *)((const NestLoopParam *)input_p3)->paramval : NULL,
				 (*index0) = input_p3 ? ((const NestLoopParam *)input_p3)->paramno : 0);
		}
		else {
			SiftAggSpec *sp = sift_agg_spec_unpack((List *)(*arg0), NULL);
			bool skip = false,
				 bad = (*flag2) ? sift_agg_fuse_probe_spec_may_raise(sp, (const SiftAggScanSrc *)(*arg1))
								: sift_agg_fuse_spec_may_raise(sp, (uint8)(*oid1), &skip);
			sift_agg_spec_free(sp);
			((*flag0) = bad, (*flag1) = skip);
		}
	); }

SiftStatus sift_ca_register(PlannerInfo *arg0, RelOptInfo *arg1, Plan *arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			PlannerInfo *r = (PlannerInfo *)arg0;
			RelOptInfo *dim = (RelOptInfo *)arg1, *sl = dim->relid ? r->simple_rel_array[dim->relid] : NULL;
			Index orig = dim->relid, rti = orig;
			RangeTblEntry *rte;
			if (!orig || dim->rtekind != RTE_SUBQUERY || (sl && sl->subroot == dim->subroot))
				goto done;
			rte = planner_rt_fetch(rti, r);
			if (sl) {
				SubqueryScan *sc = castNode(SubqueryScan, (Plan *)arg2);
				RelOptInfo *reg = makeNode(RelOptInfo);
				rte = copyObject(rte), rte->subquery = NULL, expand_planner_arrays(r, 1),
				r->parse->rtable = lappend(r->parse->rtable, rte),
				r->simple_rte_array[rti = list_length(r->parse->rtable)] = rte, sc->scan.scanrelid = rti;
				ChangeVarNodes((Node *)(sc->scan.plan.targetlist = copyObject(sc->scan.plan.targetlist)),
							   orig, rti, 0),
					ChangeVarNodes((Node *)(sc->scan.plan.qual = copyObject(sc->scan.plan.qual)), orig, rti,
								   0);
				*reg = *dim, reg->relid = rti, reg->relids = bms_make_singleton(rti), dim = reg;
			}
			r->simple_rel_array[rti] = dim;
			foreach_node (TargetEntry, te, dim->subroot->processed_tlist)
				if (!te->resjunk && te->resno > list_length(rte->eref->colnames))
					rte->eref->colnames = lappend(rte->eref->colnames, makeString(te->resname));
		}
	done:
		(void)0;
	); }

SiftStatus sift_ca_aggref(bool flag0, Expr *arg0, List *arg1, List *arg2, List *arg3, void **arg4, int32 index0, uint32 oid1, uint32 oid2, uint32 oid3, uint32 oid4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Aggref *ag = makeNode(Aggref);
		*ag = (Aggref){.xpr = {T_Aggref},
					   .aggfnoid = oid1,
					   .aggtype = oid2,
					   .aggcollid = oid3,
					   .inputcollid = oid4,
					   .aggstar = flag0,
					   .aggfilter = (Expr *)arg0,
					   .args = (List *)arg1,
					   .aggargtypes = (List *)arg2,
					   .aggorder = (List *)arg3,
					   .aggkind = AGGKIND_NORMAL,
					   .aggsplit = AGGSPLIT_SIMPLE,
					   .aggno = -1,
					   .aggtransno = -1,
					   .location = index0};
		(*arg4) = ag;
	); }

SiftStatus sift_ca_list(bool flag0, bool flag1, bool flag2, void *arg0, void **arg1, List *arg2, int32 index0, int32 index1, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg1) = index1 == 1	? (void *)list_make2(arg0, arg2)
				  : index1 == 2 ? (void *)list_copy_tail((const List *)arg0, index0)
				  : index1 == 3 ? (void *)list_copy((const List *)arg0)
				  : index1 == 4 ? (void *)list_concat((List *)arg0, (List *)arg2)
				  : index1 == 5 ? (list_free((List *)arg0), NULL)
				  : index1 == 6 ? (bms_free((Bitmapset *)arg0), NULL)
				  : flag0		? (void *)bms_add_member((Bitmapset *)arg0, index0)
				  : flag1		? (void *)lappend_oid((List *)arg0, oid1)
				  : flag2		? (void *)lappend_int((List *)arg0, index0)
								: (void *)lappend((List *)arg0, arg2);
	); }

SiftStatus sift_ca_custom(bool flag0, bool flag1, bool *flag2, bool flag3, bool flag4, void **arg0, void **arg1, void **arg2, void **arg3, void *input_p0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		flag4	? (void)(((CustomScanState *)(*arg0))->custom_ps = (List *)(*arg1))
		: flag0 ? (void)(((CustomScan *)(*arg0))->custom_scan_tlist = (List *)(*arg1))
		: flag1 ? (void)((*flag2) = IsA((Plan *)(*arg0), CustomScan) &&
									((CustomScan *)(*arg0))->methods == &sift_agg_window_plan_methods)
		: flag3
			? (void)((*arg2) = flatCopyTargetEntry((TargetEntry *)(*arg0)),
					 (*arg1) ? (void)(((TargetEntry *)(*arg2))->expr = (Expr *)(*arg1)) : (void)0)
			: (void)((
				  (*arg0) = NULL,
				  (*arg1) = sift_vn_rewrite_aggs(
					  (Node *)((CustomScan *)((CustomScanState *)input_p0)->ss.ps.plan)->custom_scan_tlist),
				  (*arg2) = ((CustomScan *)((CustomScanState *)input_p0)->ss.ps.plan)->custom_scan_tlist,
				  (*arg3) = ((CustomScanState *)input_p0)->custom_ps));
	); }

SiftStatus sift_ca_change_var(Expr *arg0, void **arg1, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(ChangeVarNodes((Node *)((*arg1) = copyObject((Expr *)arg0)), index0, 1, 0)); }
SiftStatus sift_ca_members(bool flag0, const Bitmapset *arg0, const Bitmapset *arg1, int32 index0, int32 *index1) {
	(*index1) = flag0 ? (int32)bms_is_subset((const Bitmapset *)arg0, (const Bitmapset *)arg1)
					  : bms_next_member((const Bitmapset *)arg0, index0);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_window(const WindowFunc *win, void **filter, Oid *fn, Oid *type, Oid *collation, Oid *input_collation, int32 *location, bool *star) {
	*filter = win->aggfilter;
	*fn = win->winfnoid;
	*type = win->wintype;
	*collation = win->wincollid;
	*input_collation = win->inputcollid;
	*location = win->location;
	*star = win->winstar;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_list_number(const List *items, int32 index, bool oid, uint64 *value) {
	*value = oid ? (uint64)list_nth_oid(items, index) : (uint64)list_nth_int(items, index);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_limit(Query *arg0, uint64 *value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)arg0;
		Query sh = *s;
		const Const *lim = (s->limitOption == LIMIT_OPTION_COUNT && s->limitCount && !s->hasAggs &&
							!s->groupClause && s->sortClause)
							   ? (const Const *)eval_const_expressions(NULL, s->limitCount)
							   : NULL;
		int64 k = (lim && IsA(lim, Const) && !lim->constisnull && lim->consttype == INT8OID)
					  ? DatumGetInt64(lim->constvalue)
					  : 0;
		sh.limitCount = NULL;
		(*value0) = (k >= 1 && k <= 32 && sift_agg_one_table(&sh) && !rt_fetch(1, s->rtable)->tablesample &&
					 !(k == 1 && count_nonjunk_tlist_entries(s->targetList) == 1 &&
					   !get_sortgroupclause_tle(linitial(s->sortClause), s->targetList)->resjunk))
						? (uint64)k
						: 0;
	); }

SiftStatus sift_ca_window_clause(bool flag0, bool flag1, Query *arg0, TargetEntry *arg1, void **arg2, uint32 oid1, uint32 *oid2, uint32 oid3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)arg0;
		Oid lt = InvalidOid, eq = InvalidOid;
		if (flag0)
			get_sort_group_operators(oid1, true, true, false, &lt, &eq, NULL, NULL),
				(*oid2) = eq,
				(*arg2) = flag1 ? (void *)sift_agg_add_sort_clause((TargetEntry *)arg1, s->targetList, true)
								: (void *)get_sortgroupref_clause_noerr(oid3, (List *)arg1);
		else {
			WindowClause *w = makeNode(WindowClause);
			*w = (WindowClause){
				.type = T_WindowClause, .partitionClause = s->groupClause, .orderClause = (List *)arg1};
			s->groupClause = s->sortClause = NIL;
			s->limitCount = NULL;
			(*arg2) = w;
		}
	); }

SiftStatus sift_ca_unique(bool *flag0, const SiftAggKey *arg1, int32 index0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)((*flag0) =
				   !has_subclass(oid1) && sift_agg_unique_key(oid1, 1, 0, index0, (const SiftAggKey *)arg1));
	); }

SiftStatus sift_ca_int_const(void **arg1, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY((void)((*arg1) = makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(index0), false, true))); }
SiftStatus sift_ca_subquery(bool flag0, Query *arg0, RangeTblEntry *arg1, Query *arg2, List *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)arg0;
		(void)(((RangeTblEntry *)arg1)->subquery = (Query *)arg2,
			   flag0 ? (void)(s->jointree->quals = arg3 ? (Node *)make_ands_explicit((List *)arg3) : NULL)
					 : (void)0);
	); }

SiftStatus sift_ca_distinct(Query *arg0, List *arg1, int32 index0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)arg0;
		(void)(s->sortClause = (List *)arg1, s->distinctClause = list_copy_head(s->sortClause, index0),
			   s->windowClause = NIL, s->hasWindowFuncs = false, s->hasDistinctOn = true);
	); }

SiftStatus
sift_ca_row(List *arg1, void **arg2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		RowExpr *r = makeNode(RowExpr);
		*r = (RowExpr){.xpr = {T_RowExpr},
					   .args = (List *)arg1,
					   .row_typeid = RECORDOID,
					   .row_format = COERCE_IMPLICIT_CAST,
					   .location = -1};
		for (int i = 1; i <= list_length(r->args); i++)
			r->colnames = lappend(r->colnames, makeString(psprintf("c%d", i)));
		(*arg2) = r;
	); }

SiftStatus sift_ca_subscript(Expr *arg1, void **arg2, int32 index1, uint32 oid1, uint32 oid2, uint32 oid3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*(SubscriptingRef *)((*arg2) = makeNode(SubscriptingRef)) = (SubscriptingRef){
			.xpr = {T_SubscriptingRef},
			.refcontainertype = oid1,
			.refelemtype = oid2,
			.refrestype = oid1,
			.reftypmod = -1,
			.refcollid = oid3,
			.reflowerindexpr =
				list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true)),
			.refupperindexpr =
				list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(index1), false, true)),
			.refexpr = (Expr *)arg1};
	); }

SiftStatus
sift_ca_entry(bool flag0, bool flag1, bool flag2, const TargetEntry *arg1, Expr *arg2, void **arg3,
			  char *arg4, void **arg5, int32 index1, int32 index2, int32 index3, uint32 oid1, uint32 oid2,
			  uint32 oid3, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Expr *v = (Expr *)makeVar(oid1, (AttrNumber)index1, oid2, index2, oid3, 0);
		v = flag0 ? (Expr *)makeRelabelType(v, oid2, index3, oid3, COERCE_IMPLICIT_CAST) : v;
		(*arg3) = arg1
			? (void)((*arg5) = makeTargetEntry(arg2 ? (Expr *)arg2 : v, ((const TargetEntry *)arg1)->resno,
											   ((const TargetEntry *)arg1)->resname,
											   ((const TargetEntry *)arg1)->resjunk),
					 ((TargetEntry *)(*arg5))->ressortgroupref =
						 flag1 ? 0 : ((const TargetEntry *)arg1)->ressortgroupref),
		(*arg5)
			: flag2 ? (void *)makeTargetEntry((Expr *)arg2, (AttrNumber)index1, (char *)arg4, flag1)
					: (void *)v;
	); }

SiftStatus sift_ca_build_group_subquery(Query *arg0, List *arg1, Expr *arg2, List *arg3, void **arg4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)arg0;
		Query *g = copyObject(s);
		g->targetList = (List *)arg1, g->windowClause = NIL, g->hasWindowFuncs = false, g->hasAggs = true,
		g->groupClause = list_copy((List *)arg3);
		sift_agg_tlist_add(&g->targetList, (Expr *)arg2, pstrdup("a"), false);
		(*arg4) = g;
	); }

SiftStatus sift_ca_build_unnest_projection(Query *s, bool flag0, List *arg1, Expr *arg2, List *arg3, void *arg4, void **arg5, int32 index1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		RangeTblEntry *grte = makeNode(RangeTblEntry), *urte = makeNode(RangeTblEntry);
		RangeTblFunction *rf = makeNode(RangeTblFunction);
		Expr *el = (Expr *)arg2;
		Oid et = exprType((Node *)el), ec = exprCollation((Node *)el);
		FuncExpr *fn = makeFuncExpr(F_UNNEST_ANYARRAY, et,
									list_make1(makeVar(1, index1 + 1, get_array_type(et), -1, ec, 0)), ec, ec,
									COERCE_EXPLICIT_CALL);
		Query *top;
		int f = 1;
		*grte = (RangeTblEntry){.type = T_RangeTblEntry,
								.rtekind = RTE_SUBQUERY,
								.subquery = s,
								.inFromCl = true,
								.eref = makeAlias("g", lappend((List *)arg1, makeString(pstrdup("a"))))};
		fn->funcretset = true, rf->funcexpr = (Node *)fn;
		foreach_ptr (Expr, arg, IsA(el, RowExpr) ? ((RowExpr *)el)->args : list_make1(el))
			rf->funccolcount++,
				rf->funccolnames = lappend(rf->funccolnames, makeString(psprintf("c%d", f++))),
				rf->funccoltypes = lappend_oid(rf->funccoltypes, exprType((const Node *)arg)),
				rf->funccoltypmods =
					lappend_int(rf->funccoltypmods, IsA(el, RowExpr) ? exprTypmod((const Node *)arg) : -1),
				rf->funccolcollations = lappend_oid(rf->funccolcollations, exprCollation((const Node *)arg));
		*urte = (RangeTblEntry){
			.type = T_RangeTblEntry,
			.rtekind = RTE_FUNCTION,
			.functions = list_make1(rf),
			.funcordinality = flag0,
			.lateral = true,
			.inFromCl = true,
			.eref = makeAlias("u", flag0 ? lappend(list_copy(rf->funccolnames), makeString(pstrdup("rn")))
										 : list_copy(rf->funccolnames))};
		top = sift_agg_make_query(list_make2(grte, urte), NIL, list_make2(sift_agg_rtr(1), sift_agg_rtr(2)),
								  NULL, NIL);
		top->targetList = (List *)arg3, top->windowClause = flag0 ? NIL : list_make1(copyObject(arg4)),
		top->hasWindowFuncs = !flag0, (*arg5) = top;
	); }

SiftStatus sift_ca_group_target(bool flag0, bool flag1, bool flag2, void **arg0, void **arg1, void **arg2, void **arg3, void **arg4, int32 index1, uint32 oid1, bool input_b2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query *s = (Query *)(*arg0);
		if (flag1) {
			TargetEntry *te = copyObject(get_sortgroupclause_tle((SortGroupClause *)(*arg1), s->targetList));
			te->resno = (AttrNumber)index1;
			te->resjunk = flag2;
			flag2 ? (void)(te->ressortgroupref = ((SortGroupClause *)(*arg2))->tleSortGroupRef = oid1)
				  : (void)(te->resname = psprintf("k%d", index1));
			((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = te,
			 (*arg4) = input_b2 ? NULL : makeString(te->resname));
		}
		else
			flag0 ? sift_agg_cut_mark((Aggref *)(*arg1), (SiftCut){(SiftCutKind)oid1, index1})
				  : (void)((*arg3) = flag2 ? (void *)sift_agg_arg_list(copyObject((*arg1)))
										   : (void *)((RowExpr *)(*arg1))->args);
	); }

SiftStatus sift_ca_unwrap(TargetEntry *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TargetEntry *te = (TargetEntry *)arg1;
		Expr *val = linitial(((WindowFunc *)te->expr)->args);
		int32 mod = exprTypmod((Node *)te->expr);
		Oid coll = exprCollation((Node *)te->expr);
		te->expr =
			exprTypmod((Node *)val) == mod && exprCollation((Node *)val) == coll
				? val
				: (Expr *)makeRelabelType(val, exprType((Node *)te->expr), mod, coll, COERCE_IMPLICIT_CAST);
	); }

static inline bool sift_calendar_stride_ok(int64 stride) { return stride == SIFT_DATEBIN_DAY || stride == SIFT_DATEBIN_WEEK || stride == SIFT_DATEBIN_MONTH || stride == SIFT_DATEBIN_QUARTER || stride == SIFT_DATEBIN_YEAR; }

SiftStatus sift_pg_plan_memory_context_alloc(void *p_0, void *p_1, int64 *i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Jsonb *jb = memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0);
		(*i_1) = JB_ROOT_COUNT(jb);
		(*u_1) = JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb);
	); }
SiftStatus sift_pg_plan_direct_function_call1(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) DirectFunctionCall1(jsonb_array_length, PointerGetDatum(memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0)))); }
uint64 sift_pg_plan_read_uintptr_t(void) { return (uintptr_t) CurrentMemoryContext; }
uint64 sift_pg_plan_read_arg(const void *p0) { return (uintptr_t) ((const RelabelType *) p0)->arg; }
uint64 sift_pg_plan_read_clause(const void *p0) { return (uintptr_t) ((const RestrictInfo *) p0)->clause; }
uint64 sift_pg_plan_read_str_val(const void *p0) { return (uintptr_t) strVal(unconstify(void *, p0)); }
void * sift_pg_plan_query_state(const void *query, void **plan) {
	const QueryDesc *qd = query;

	*plan = qd->planstate;
	return qd->estate;
}
uint64 sift_pg_plan_read_es_query_cxt(const void *p0) { return (uintptr_t) ((const EState *) p0)->es_query_cxt; }
uint64 sift_pg_plan_read_func_expr(const void *p0) {
	return (uint64) (IsA(p0, Var)			 ? 1
					 : IsA(p0, Const)		 ? 2
					 : IsA(p0, FuncExpr)	 ? 3
					 : IsA(p0, OpExpr)		 ? 4
					 : IsA(p0, RelabelType)	 ? 5
					 : IsA(p0, Param)		 ? 6
					 : IsA(p0, NullTest)	 ? 7
					 : IsA(p0, BoolExpr)	 ? 8
					 : IsA(p0, Aggref)		 ? 9
					 : IsA(p0, RestrictInfo) ? 10
					 : IsA(p0, Query)		 ? 11
					 : IsA(p0, SubLink)		 ? 12
					 : IsA(p0, JoinExpr)	 ? 13
					 : IsA(p0, CustomPath)	 ? 14
					 : IsA(p0, IndexPath)	 ? 15
											 : 0);
}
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
	uint64 fl = (q->rowMarks != NIL ? 1ULL : 0ULL) | (q->hasModifyingCTE ? 2ULL : 0ULL) |
				(q->cteList != NIL ? 4ULL : 0ULL) | (q->hasSubLinks ? 8ULL : 0ULL) |
				(q->hasWindowFuncs ? 16ULL : 0ULL) | (q->groupingSets != NIL ? 32ULL : 0ULL) |
				(q->distinctClause != NIL ? 64ULL : 0ULL) | (q->havingQual != NULL ? 128ULL : 0ULL) |
				(q->setOperations != NULL ? 256ULL : 0ULL) | (q->hasRowSecurity ? 512ULL : 0ULL) |
				(q->hasAggs ? 1024ULL : 0ULL) | (q->hasDistinctOn ? 2048ULL : 0ULL) |
				(q->hasTargetSRFs ? 4096ULL : 0ULL) | (q->groupClause != NIL ? 8192ULL : 0ULL) |
				(XactIsoLevel == XACT_SERIALIZABLE ? 16384ULL : 0ULL) | (sift_enable_agg ? 32768ULL : 0ULL) |
				(sift_agg_scope ? 65536ULL : 0ULL) | (sift_agg_force ? 131072ULL : 0ULL);
	memcpy(o, (uint64[8]) {q->commandType, fl, (uintptr_t) q->rtable, (uintptr_t) q->targetList, (uintptr_t) q->cteList, (uintptr_t) q->groupClause, (uintptr_t) q->distinctClause, (uintptr_t) (q->jointree ? q->jointree->fromlist : NIL)}, 64);
	return 1;
}
uint64 sift_pg_plan_read_lateral(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const RangeTblEntry *rte = p0;
	uint64 fl = (rte->lateral ? 1U : 0U) | (rte->securityQuals != NIL ? 2U : 0U) | (rte->inh ? 4U : 0U) |
				(rte->security_barrier ? 8U : 0U) | (rte->tablesample != NULL ? 16U : 0U);
#if PG_VERSION_NUM >= 180000
	if (rte->rtekind == RTE_GROUP)
		fl |= 32U;
#endif
	memcpy(o,
		   (uint64[7]){rte->rtekind, rte->relid, fl, rte->ctelevelsup,
					   (uintptr_t) (rte->eref && rte->eref->aliasname ? rte->eref->aliasname : ""),
					   (uintptr_t) (rte->rtekind == RTE_CTE ? rte->ctename : NULL), (uintptr_t) rte->subquery},
		   56);
	return 1;
}
uint64 sift_pg_plan_read_expr(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){
			   (uintptr_t) ((const TargetEntry *) p0)->expr, (uint64) (int64) ((const TargetEntry *) p0)->resno,
			   ((const TargetEntry *) p0)->resjunk, ((const TargetEntry *) p0)->ressortgroupref,
			   (uintptr_t) (((const TargetEntry *) p0)->resname ? ((const TargetEntry *) p0)->resname : "")},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_parse(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){(uintptr_t) (p0 ? ((const PlannerInfo *) p0)->parse : NULL),
					   p0 ? ((const PlannerInfo *) p0)->query_level : 1,
					   p0 ? ((const PlannerInfo *) p0)->simple_rel_array_size : 0,
					   (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->simple_rel_array : NULL),
					   (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->upper_targets[UPPERREL_DISTINCT] : NULL)},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_max(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){(uintptr_t) ((const CommonTableExpr *) p0)->ctename,
					   ((const CommonTableExpr *) p0)->cterecursive,
					   ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeAlways	? 1
					   : ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeNever ? 2
																								: 0,
					   Max(((const CommonTableExpr *) p0)->cterefcount, 0),
					   (uintptr_t) ((const CommonTableExpr *) p0)->ctequery},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_tle_sort_group_ref(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){((const SortGroupClause *) p0)->tleSortGroupRef, ((const SortGroupClause *) p0)->eqop,
					   ((const SortGroupClause *) p0)->sortop, ((const SortGroupClause *) p0)->nulls_first,
					   ((const SortGroupClause *) p0)->hashable},
		   40);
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
uint64 sift_pg_plan_read_list_nth_cell(const void *p0, const void *p1, int64 i0) {
	list_nth_cell((List *) p0, (int) (i0 - 10))->ptr_value = (void *) p1;
	return 1;
}
uint64 sift_pg_plan_read_min(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AggPlan *p = p0;
	memcpy(o,
		   (uint64[11]){p->xseed && p->xseed->unnest, p->xseed ? p->xseed->elem.fn : 0,
						p->xseed ? (uint64) (int64) p->xseed->elem.group_leaf : (uint64) (int64) -1,
						p->xseed ? (uint64) (int64) p->xseed->elem.attno : 0, p->rel ? p->rel->relid : 0,
						p->index ? (uint64) Min(p->index->ncolumns, INDEX_MAX_KEYS) : 0,
						(uintptr_t) (p->index ? p->index->indexkeys : NULL), (uint64) (int64) p->sch.natts,
						(uintptr_t) p->leaves.first, (uintptr_t) p->leaves.schema, p->why},
		   88);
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
	memcpy(o,
		   (uint64[4]){cs && cs->methods == &sift_agg_two_plan_methods,
					   (uintptr_t) (cs && cs->methods == &sift_agg_two_plan_methods
										? sift_agg_two_input_states((const CustomScanState *) ps)
										: NULL),
					   cs && sift_is_agg_scan(cs),
					   (uintptr_t) (IsA(ps, CteScanState) ? ((const CteScanState *) ps)->cteplanstate : NULL)},
		   32);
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
	memcpy(o,
		   (uint64[9]){((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel,
					   ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel,
					   (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys,
					   ((const ScopeShow *) p0)->spec->once,
					   ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const,
					   (uintptr_t) ((const ScopeShow *) p0)->fallback},
		   72);
	return 1;
}
uint64 sift_pg_plan_read_spec_6_6(const void *p0, const void *p1) { return sift_pg_plan_read_spec_6_5(p0, p1); }
uint64 sift_pg_plan_read_spec_6_7(const void *p0, const void *p1) { return sift_pg_plan_read_spec_6_5(p0, p1); }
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
static IndexOptInfo * plan_index(const RelOptInfo *rel, Oid oid) {
	SIFT_LINEAR_WALK(walk, list_length(rel->indexlist));
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		SIFT_WALK_STEP(walk);
		if (ix->indexoid == oid)
			return ix;
	}
	return NULL;
}
uint64 sift_pg_plan_read_agg_spec_part_oid(const void *p0, const void *p1, int64 i0) {
	const AggPlan *p = p0;
	Oid			oid = sift_agg_spec_part_oid(&p->spec, (int) i0);
	IndexOptInfo *ix = plan_index(p1, oid);
	return ((uint64) oid << 32) | (sift_agg_spec_part_is_table(&p->spec, (int) i0) ? 1U : 0U) |
		   (ix && ix->indexprs != NIL ? 2U : 0U) | (ix && ix->indpred != NIL ? 4U : 0U) |
		   (ix ? ((uint64) ix->ncolumns << 8) | ((uint64) ix->nkeycolumns << 16) : 0);
}
uint64 sift_pg_plan_read_spec_part_info(const void *spec, int k) { return ((uint64) sift_agg_spec_part_oid(spec, k) << 1) | (sift_agg_spec_part_is_table(spec, k) ? 1U : 0U); }
uint64 sift_pg_plan_read_foreach_ptr(const void *p0, const void *p1, int64 i0) {
	const IndexOptInfo *ix = plan_index(p0, (Oid) (uintptr_t) p1);
	return ix ? (uint64) (int64) ix->indexkeys[i0] : 0;
}
