/*
 * agg/fuse/safety_plan.c - plan-tree raising and unconditional-execution walkers for SiftAggFuse (agg/fuse/safety_int.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/call_raises.h"
#include "agg/ext.h"
#include "agg/fuse/keys.h"
#include "agg/first/node.h"
#include "agg/fuse/safety_int.h"
#include "agg/int_bounds.h"
#include "agg/plan_id.h"
#include "agg/session.h"
#include "agg/sort_raises.h"
#include "agg/two/two.h"
#include "agg/vexpr.h"
#include "core/compat.h"

static bool
custom_session_dependent(const CustomScan *cs)
{
	return sift_agg_session_dependent((Node *) cs->custom_exprs) ||
		sift_agg_session_dependent((Node *) cs->custom_private);
}

static bool
plan_node_session_dependent(const Plan *plan, const PlannedStmt *stmt)
{
	if (sift_agg_session_dependent((Node *) plan->targetlist) ||
		sift_agg_session_dependent((Node *) plan->qual) ||
		sift_agg_session_dependent((Node *) plan->initPlan))
		return true;
	switch (nodeTag(plan))
	{
		case T_CustomScan:
			return custom_session_dependent((const CustomScan *) plan);
		case T_Append:
#if PG_VERSION_NUM >= 180000
			return SIFT_APPEND_HAS_PART_PRUNE((const Append *) plan) &&
				sift_agg_session_dependent(list_nth(stmt->partPruneInfos, ((const Append *) plan)->part_prune_index));
#else
			return sift_agg_session_dependent((Node *) ((const Append *) plan)->part_prune_info);
#endif
		case T_MergeAppend:
#if PG_VERSION_NUM >= 180000
			return SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *) plan) &&
				sift_agg_session_dependent(list_nth(stmt->partPruneInfos, ((const MergeAppend *) plan)->part_prune_index));
#else
			return sift_agg_session_dependent((Node *) ((const MergeAppend *) plan)->part_prune_info);
#endif
		case T_Result:
			return sift_agg_session_dependent(((const Result *) plan)->resconstantqual);
		case T_IndexScan:
			return sift_agg_session_dependent((Node *) ((const IndexScan *) plan)->indexqual) ||
				sift_agg_session_dependent((Node *) ((const IndexScan *) plan)->indexqualorig) ||
				sift_agg_session_dependent((Node *) ((const IndexScan *) plan)->indexorderby) ||
				sift_agg_session_dependent((Node *) ((const IndexScan *) plan)->indexorderbyorig);
		case T_IndexOnlyScan:
			return sift_agg_session_dependent((Node *) ((const IndexOnlyScan *) plan)->indexqual) ||
				sift_agg_session_dependent((Node *) ((const IndexOnlyScan *) plan)->recheckqual) ||
				sift_agg_session_dependent((Node *) ((const IndexOnlyScan *) plan)->indexorderby);
		case T_BitmapIndexScan:
			return sift_agg_session_dependent((Node *) ((const BitmapIndexScan *) plan)->indexqual) ||
				sift_agg_session_dependent((Node *) ((const BitmapIndexScan *) plan)->indexqualorig);
		case T_BitmapHeapScan:
			return sift_agg_session_dependent((Node *) ((const BitmapHeapScan *) plan)->bitmapqualorig);
		case T_TidScan:
			return sift_agg_session_dependent((Node *) ((const TidScan *) plan)->tidquals);
		case T_TidRangeScan:
			return sift_agg_session_dependent((Node *) ((const TidRangeScan *) plan)->tidrangequals);
		case T_FunctionScan:
			return sift_agg_session_dependent((Node *) ((const FunctionScan *) plan)->functions);
		case T_TableFuncScan:
			return sift_agg_session_dependent((Node *) ((const TableFuncScan *) plan)->tablefunc);
		case T_SampleScan:
			return sift_agg_session_dependent((Node *) ((const SampleScan *) plan)->tablesample);
		case T_ValuesScan:
			return sift_agg_session_dependent((Node *) ((const ValuesScan *) plan)->values_lists);
		case T_Limit:
			return sift_agg_session_dependent(((const Limit *) plan)->limitCount) ||
				sift_agg_session_dependent(((const Limit *) plan)->limitOffset);
		case T_WindowAgg:
			{
				const WindowAgg *wa = (const WindowAgg *) plan;

				return sift_agg_session_dependent(wa->startOffset) ||
					sift_agg_session_dependent(wa->endOffset) ||
					sift_agg_session_dependent((Node *) wa->runCondition);
			}
		case T_Memoize:
			return sift_agg_session_dependent((Node *) ((const Memoize *) plan)->param_exprs);
		case T_Hash:
			return sift_agg_session_dependent((Node *) ((const Hash *) plan)->hashkeys);
		case T_HashJoin:
			return sift_agg_session_dependent((Node *) ((const HashJoin *) plan)->join.joinqual) ||
				sift_agg_session_dependent((Node *) ((const HashJoin *) plan)->hashclauses) ||
				sift_agg_session_dependent((Node *) ((const HashJoin *) plan)->hashkeys);
		case T_MergeJoin:
			return sift_agg_session_dependent((Node *) ((const MergeJoin *) plan)->join.joinqual) ||
				sift_agg_session_dependent((Node *) ((const MergeJoin *) plan)->mergeclauses);
		case T_NestLoop:
			foreach_node(NestLoopParam, param, ((const NestLoop *) plan)->nestParams)
				if (sift_agg_session_dependent((Node *) param->paramval))
					return true;
			return sift_agg_session_dependent((Node *) ((const NestLoop *) plan)->join.joinqual);
		default:
			return false;
	}
}

static bool
plan_session_dependent(PlanState *ps, void *arg)
{
	check_stack_depth();
	if (plan_node_session_dependent(ps->plan, ps->state->es_plannedstmt))
		return true;
	if (IsA(ps, CteScanState))
	{
		PlanState  *producer = ((CteScanState *) ps)->cteplanstate;
		bool		found;

		hash_search(arg, &producer, HASH_ENTER, &found);
		if (!found && plan_session_dependent(producer, arg))
			return true;
	}
	if (IsA(ps->plan, CustomScan) && ((const CustomScan *) ps->plan)->methods == &sift_agg_two_plan_methods)
		foreach_ptr(PlanState, input, sift_agg_two_input_states((const CustomScanState *) ps))
			if (plan_session_dependent(input, arg))
				return true;
	return planstate_tree_walker(ps, plan_session_dependent, arg);
}

bool
sift_agg_fuse_session_dependent(PlanState *arm)
{
	HASHCTL		ctl = {.keysize = sizeof(PlanState *),.entrysize = sizeof(PlanState *),.hcxt = arm->state->es_query_cxt};
	HTAB	   *visited;
	bool		dependent;

	/* ExecScan applies the arm's own projection and HAVING when that arm returns rows. */
	if (custom_session_dependent((const CustomScan *) arm->plan) ||
		sift_agg_session_dependent((Node *) arm->plan->initPlan))
		return true;
	visited = hash_create("sift fuse session dependencies", 32, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	dependent = planstate_tree_walker(arm, plan_session_dependent, visited);
	hash_destroy(visited);
	return dependent;
}

static const SiftAggFuseArm *
find_fuse_arm(EState *estate, const Plan *plan)
{
	if (estate == NULL || plan == NULL)
		return NULL;
	foreach_ptr(SiftAggFuseArm, arm, sift_agg_fuse_reg(estate)->arms)
		if (arm->owner != NULL && ((const PlanState *) arm->owner)->plan == plan)
			return arm;
	return NULL;
}

static bool
initplans_may_raise(PlanRaiseWalk *w, const List *inits)
{
	foreach_node(SubPlan, sp, inits)
		if ((sp->subLinkType != CTE_SUBLINK && sp->subLinkType != EXISTS_SUBLINK &&
			 sp->subLinkType != ANY_SUBLINK && sp->subLinkType != ALL_SUBLINK) ||
			sp->useHashTable ||
			sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) sp->args) ||
			sift_agg_fuse_virtual_expr_may_raise(NULL, sp->testexpr) ||
			w->planned == NULL || sp->plan_id < 1 || sp->plan_id > list_length(w->planned->subplans) ||
			sift_agg_fuse_plan_may_raise(w, (const Plan *) list_nth(w->planned->subplans, sp->plan_id - 1), 0))
			return true;
	return false;
}

static bool
is_two_level_scan(const CustomScan *cs)
{
	return cs->methods != NULL && cs->methods->CustomName != NULL &&
		strcmp(cs->methods->CustomName, "Sift Two-Level Aggregate") == 0;
}

static bool
two_dim_may_raise(const List *dm)
{
	const List *ops = list_length(dm) >= 4 ? (const List *) lfourth(dm) : NIL;

	if ((list_length(dm) >= 2 && sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) lsecond(dm))) ||
		(list_length(dm) >= 3 && sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) lthird(dm))) ||
		(list_length(ops) >= 4 && sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) lfourth(ops))))
		return true;
	if (ops != NIL)
		foreach_oid(op, (const List *) linitial(ops))
			if (op >= FirstNormalObjectId)
				return true;
	return false;
}

static bool
two_post_may_raise(const CustomScan *cs, const List *dims_priv, uint8 target_raise_mask)
{
	const List *priv = cs->custom_private;

	if ((priv != NIL && sift_agg_fuse_spec_may_raise(sift_agg_spec_unpack(linitial(priv), NULL), target_raise_mask, NULL)) ||
		(list_length(priv) >= 2 && sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) lsecond(priv))) ||
		(list_length(dims_priv) >= 2 && sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) lsecond(dims_priv))))
		return true;
	if (list_length(priv) >= 4)
		foreach_ptr(List, s, (const List *) lfourth(priv))
			if ((Oid) lsecond_int(s) >= FirstNormalObjectId)
				return true;
	return false;
}

static bool
two_level_priv_may_raise(const CustomScan *cs, uint8 target_raise_mask)
{
	const List *dims_priv = list_length(cs->custom_private) >= 5 ? (const List *) list_nth(cs->custom_private, 4) : NIL;
	const List *dims = dims_priv != NIL ? (const List *) linitial(dims_priv) : NIL;

	if (two_post_may_raise(cs, dims_priv, target_raise_mask))
		return true;
	foreach_ptr(List, dm, dims)
		if (two_dim_may_raise(dm))
			return true;
	return false;
}

static bool
win_op_raises(Oid op)
{
	Oid			fn;

	return !OidIsValid(op) || op >= FirstNormalObjectId ||
		!OidIsValid(fn = get_opcode(op)) || fn >= FirstNormalObjectId;
}

static bool
index_oid_may_raise(Oid indexid, bool allow_sift_col)
{
	HeapTuple	clstup;
	HeapTuple	ixtup;
	Form_pg_class cls;
	Form_pg_index idx;
	oidvector  *indclass;
	Datum		d;
	bool		is_sift_col;
	bool		isnull;

	if (!OidIsValid(indexid))
		return true;
	is_sift_col = allow_sift_col && sift_agg_rel_owned(indexid, false);
	clstup = SearchSysCache1(RELOID, ObjectIdGetDatum(indexid));
	if (!HeapTupleIsValid(clstup))
		return true;
	cls = (Form_pg_class) GETSTRUCT(clstup);
	if (!OidIsValid(cls->relam) || (cls->relam >= FirstNormalObjectId && !is_sift_col))
	{
		ReleaseSysCache(clstup);
		return true;
	}
	ReleaseSysCache(clstup);

	ixtup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexid));
	if (!HeapTupleIsValid(ixtup))
		return true;
	idx = (Form_pg_index) GETSTRUCT(ixtup);
	if (is_sift_col)
	{
		(void) SysCacheGetAttr(INDEXRELID, ixtup, Anum_pg_index_indexprs, &isnull);
		if (!isnull)
		{
			ReleaseSysCache(ixtup);
			return true;
		}
		(void) SysCacheGetAttr(INDEXRELID, ixtup, Anum_pg_index_indpred, &isnull);
		if (!isnull)
		{
			ReleaseSysCache(ixtup);
			return true;
		}
	}
	d = SysCacheGetAttrNotNull(INDEXRELID, ixtup, Anum_pg_index_indclass);
	indclass = (oidvector *) DatumGetPointer(d);
	if (indclass == NULL || idx->indnkeyatts <= 0 || idx->indnatts < idx->indnkeyatts ||
		indclass->dim1 < idx->indnkeyatts)
	{
		ReleaseSysCache(ixtup);
		return true;
	}
	for (int i = 0; i < indclass->dim1; i++)
	{
		if (!OidIsValid(indclass->values[i]) || (indclass->values[i] >= FirstNormalObjectId && !is_sift_col))
		{
			ReleaseSysCache(ixtup);
			return true;
		}
	}
	for (int i = 1; i <= idx->indnatts; i++)
	{
		HeapTuple	atttup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(indexid), Int16GetDatum(i));
		Form_pg_attribute att;
		bool		bad;

		if (!HeapTupleIsValid(atttup))
		{
			ReleaseSysCache(ixtup);
			return true;
		}
		att = (Form_pg_attribute) GETSTRUCT(atttup);
		bad = att->attisdropped || !OidIsValid(att->atttypid) || agg_type_user_compared(att->atttypid);
		ReleaseSysCache(atttup);
		if (bad)
		{
			ReleaseSysCache(ixtup);
			return true;
		}
	}
	ReleaseSysCache(ixtup);
	return false;
}

static bool
cols_may_raise(const Plan *child, int ncols, const AttrNumber *col_idx, const Oid *ops)
{
	if (ncols <= 0)
		return false;
	if (child == NULL || col_idx == NULL || ops == NULL)
		return true;
	for (int i = 0; i < ncols; i++)
	{
		const TargetEntry *tle = get_tle_by_resno(child->targetlist, col_idx[i]);

		if (tle == NULL || win_op_raises(ops[i]) ||
			agg_type_user_compared(exprType((const Node *) tle->expr)))
			return true;
	}
	return false;
}

static bool
merge_append_cols_may_raise(const MergeAppend *ma)
{
	if (ma->numCols <= 0)
		return false;
	if (ma->mergeplans == NIL)
		return true;
	foreach_ptr(Plan, child, ma->mergeplans)
		if (cols_may_raise(child, ma->numCols, ma->sortColIdx, ma->sortOperators))
			return true;
	return false;
}

static bool
window_agg_may_raise(const PlanRaiseWalk *w, const WindowAgg *wa)
{
	return agg_window_frame_raises(wa->frameOptions, wa->startOffset, wa->endOffset) ||
		OidIsValid(wa->startInRangeFunc) || OidIsValid(wa->endInRangeFunc) ||
		(w->allow_cte_subplan ? (!agg_node_quiet((Node *) wa->runCondition) || agg_node_has_param((Node *) wa->runCondition)) :
		 wa->runCondition != NIL) ||
		cols_may_raise(wa->plan.lefttree, wa->partNumCols, wa->partColIdx, wa->partOperators) ||
		cols_may_raise(wa->plan.lefttree, wa->ordNumCols, wa->ordColIdx, wa->ordOperators);
}

static bool
plan_expr_unsafe(const PlanRaiseWalk *w, const Node *n)
{
	return w->reject_volatile ? !agg_node_quiet(unconstify(Node *, n)) || agg_node_has_extern_param(n) :
		sift_agg_fuse_virtual_expr_may_raise(NULL, n);
}

static bool
memoize_may_raise(PlanRaiseWalk *w, const Memoize *m)
{
	if (w->reject_volatile ? plan_expr_unsafe(w, (const Node *) m->param_exprs) :
		sift_agg_fuse_expr_may_raise(NULL, (const Node *) m->param_exprs))
		return true;
	if (m->numKeys <= 0)
		return false;
	if (m->hashOperators == NULL || list_length(m->param_exprs) < m->numKeys)
		return true;
	for (int i = 0; i < m->numKeys; i++)
	{
		const Node *e = (const Node *) list_nth(m->param_exprs, i);

		if (win_op_raises(m->hashOperators[i]) || agg_type_user_compared(exprType(e)))
			return true;
	}
	return false;
}

static bool
agg_may_raise(PlanRaiseWalk *w, const Agg *a, uint8 target_raise_mask)
{
	if (cols_may_raise(a->plan.lefttree, a->numCols, a->grpColIdx, a->grpOperators))
		return true;
	foreach_ptr(Plan, ch, a->chain)
	{
		const Agg  *ca;
		const Sort *s;

		if (!IsA(ch, Agg) || plan_expr_unsafe(w, (const Node *) ch->targetlist) ||
			plan_expr_unsafe(w, (const Node *) ch->qual) ||
			(ch->initPlan != NIL && initplans_may_raise(w, ch->initPlan)) || ch->righttree != NULL)
			return true;
		ca = (const Agg *) ch;
		if (ca->chain != NIL || cols_may_raise(a->plan.lefttree, ca->numCols, ca->grpColIdx, ca->grpOperators))
			return true;
		if (ch->lefttree == NULL)
			continue;
		s = IsA(ch->lefttree, Sort) && ch->lefttree->lefttree == NULL && ch->lefttree->righttree == NULL &&
			ch->lefttree->qual == NIL && ch->lefttree->initPlan == NIL &&
			!plan_expr_unsafe(w, (const Node *) ch->lefttree->targetlist) ? (const Sort *) ch->lefttree : NULL;
		if (s != NULL ? cols_may_raise(a->plan.lefttree, s->numCols, s->sortColIdx, s->sortOperators) :
			sift_agg_fuse_plan_may_raise(w, ch->lefttree, target_raise_mask))
			return true;
	}
	return false;
}

static bool
plan_list_may_raise(PlanRaiseWalk *w, const List *plans, uint8 target_raise_mask)
{
	foreach_ptr(Plan, child, plans)
		if (sift_agg_fuse_plan_may_raise(w, child, target_raise_mask))
			return true;
	return false;
}

static bool
single_child_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask)
{
	switch (nodeTag(plan))
	{
		case T_WindowAgg:
			return window_agg_may_raise(w, (const WindowAgg *) plan);
		case T_Agg:
			return agg_may_raise(w, (const Agg *) plan, target_raise_mask);
		case T_Sort:
			return cols_may_raise(plan->lefttree, ((const Sort *) plan)->numCols, ((const Sort *) plan)->sortColIdx, ((const Sort *) plan)->sortOperators);
		case T_IncrementalSort:
			return cols_may_raise(plan->lefttree, ((const IncrementalSort *) plan)->sort.numCols, ((const IncrementalSort *) plan)->sort.sortColIdx, ((const IncrementalSort *) plan)->sort.sortOperators);
		case T_Unique:
			return cols_may_raise(plan->lefttree, ((const Unique *) plan)->numCols, ((const Unique *) plan)->uniqColIdx, ((const Unique *) plan)->uniqOperators);
		case T_GatherMerge:
			return cols_may_raise(plan->lefttree, ((const GatherMerge *) plan)->numCols, ((const GatherMerge *) plan)->sortColIdx, ((const GatherMerge *) plan)->sortOperators);
		case T_Memoize:
			return memoize_may_raise(w, (const Memoize *) plan);
		case T_Hash:
			return plan_expr_unsafe(w, (const Node *) ((const Hash *) plan)->hashkeys);
		default:
			return false;
	}
}

static bool
scan_relation_unsafe(const PlanRaiseWalk *w, Index rel)
{
	if (w->reject_volatile)
	{
		const RangeTblEntry *rte = rt_fetch(rel, w->planned->rtable);

		if (agg_rte_raises_itself(rte) || rte->relkind == RELKIND_FOREIGN_TABLE || (rte->inh && has_subclass(rte->relid)))
			return true;
		foreach_node(AppendRelInfo, app, w->planned->appendRelations)
			if (app->child_relid == rel && OidIsValid(app->parent_reloid))
				return true;
	}
	return false;
}

bool
sift_agg_fuse_plan_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask)
{
	bool		raises = false;

	if (plan == NULL)
		return false;
	check_stack_depth();
	if (plan_expr_unsafe(w, (const Node *) plan->targetlist) ||
		plan_expr_unsafe(w, (const Node *) plan->qual) ||
		(plan->initPlan != NIL && initplans_may_raise(w, plan->initPlan)))
		return true;
	switch (nodeTag(plan))
	{
		case T_Result:
			raises = plan_expr_unsafe(w, ((const Result *) plan)->resconstantqual);
			break;
		case T_HashJoin:
			raises = plan_expr_unsafe(w, (const Node *) ((const HashJoin *) plan)->hashclauses) ||
				plan_expr_unsafe(w, (const Node *) ((const HashJoin *) plan)->join.joinqual);
			break;
		case T_MergeJoin:
			raises = plan_expr_unsafe(w, (const Node *) ((const MergeJoin *) plan)->mergeclauses) ||
				plan_expr_unsafe(w, (const Node *) ((const MergeJoin *) plan)->join.joinqual);
			break;
		case T_NestLoop:
			raises = plan_expr_unsafe(w, (const Node *) ((const NestLoop *) plan)->join.joinqual);
			break;
		case T_IndexScan:
			{
				const IndexScan *is = (const IndexScan *) plan;

				raises = scan_relation_unsafe(w, is->scan.scanrelid) || index_oid_may_raise(is->indexid, w->allow_cte_subplan) ||
					plan_expr_unsafe(w, (const Node *) is->indexqual) ||
					plan_expr_unsafe(w, (const Node *) is->indexqualorig) ||
					plan_expr_unsafe(w, (const Node *) is->indexorderby) ||
					plan_expr_unsafe(w, (const Node *) is->indexorderbyorig);
				if (!raises)
					foreach_oid(op, is->indexorderbyops)
						if (win_op_raises(op))
							return true;
				break;
			}
		case T_IndexOnlyScan:
			{
				const IndexOnlyScan *ios = (const IndexOnlyScan *) plan;

				raises = scan_relation_unsafe(w, ios->scan.scanrelid) || index_oid_may_raise(ios->indexid, w->allow_cte_subplan) ||
					plan_expr_unsafe(w, (const Node *) ios->indexqual) ||
					plan_expr_unsafe(w, (const Node *) ios->recheckqual) ||
					plan_expr_unsafe(w, (const Node *) ios->indexorderby);
				break;
			}
		case T_BitmapIndexScan:
			{
				const BitmapIndexScan *bis = (const BitmapIndexScan *) plan;

				raises = scan_relation_unsafe(w, bis->scan.scanrelid) || index_oid_may_raise(bis->indexid, w->allow_cte_subplan) ||
					plan_expr_unsafe(w, (const Node *) bis->indexqual) ||
					plan_expr_unsafe(w, (const Node *) bis->indexqualorig);
				break;
			}
		case T_BitmapHeapScan:
			raises = scan_relation_unsafe(w, ((const Scan *) plan)->scanrelid) ||
				plan_expr_unsafe(w, (const Node *) ((const BitmapHeapScan *) plan)->bitmapqualorig);
			break;
		case T_BitmapAnd:
		case T_BitmapOr:
			raises = plan_list_may_raise(w, IsA(plan, BitmapAnd) ? ((const BitmapAnd *) plan)->bitmapplans :
										 ((const BitmapOr *) plan)->bitmapplans, target_raise_mask);
			break;
		case T_TidScan:
		case T_TidRangeScan:
			raises = scan_relation_unsafe(w, ((const Scan *) plan)->scanrelid) ||
				plan_expr_unsafe(w, IsA(plan, TidScan) ?
														  (const Node *) ((const TidScan *) plan)->tidquals :
														  (const Node *) ((const TidRangeScan *) plan)->tidrangequals);
			break;
		case T_FunctionScan:
			raises = plan_expr_unsafe(w, (const Node *) ((const FunctionScan *) plan)->functions);
			break;
		case T_ValuesScan:
			raises = plan_expr_unsafe(w, (const Node *) ((const ValuesScan *) plan)->values_lists);
			break;
		case T_Limit:
			{
				const Limit *l = (const Limit *) plan;

				raises = (l->limitCount != NULL && !agg_int_const_in(l->limitCount, 0, PG_INT64_MAX, true)) ||
					(l->limitOffset != NULL && !agg_int_const_in(l->limitOffset, 0, PG_INT64_MAX, true)) ||
					cols_may_raise(plan->lefttree, l->uniqNumCols, l->uniqColIdx, l->uniqOperators);
				break;
			}
		case T_WindowAgg:
		case T_Sort:
		case T_IncrementalSort:
		case T_Unique:
		case T_Agg:
		case T_GatherMerge:
		case T_Memoize:
		case T_Hash:
			raises = single_child_may_raise(w, plan, target_raise_mask);
			break;
		case T_Group:
			raises = cols_may_raise(plan->lefttree, ((const Group *) plan)->numCols,
									((const Group *) plan)->grpColIdx, ((const Group *) plan)->grpOperators);
			break;
		case T_SetOp:
			raises = cols_may_raise(plan->lefttree, ((const SetOp *) plan)->numCols,
									SIFT_SETOP_COL_IDX((const SetOp *) plan), SIFT_SETOP_OPERATORS((const SetOp *) plan));
			break;
		case T_RecursiveUnion:
			raises = cols_may_raise(plan->lefttree, ((const RecursiveUnion *) plan)->numCols,
									((const RecursiveUnion *) plan)->dupColIdx,
									((const RecursiveUnion *) plan)->dupOperators);
			break;
		case T_SubqueryScan:
			raises = sift_agg_fuse_plan_may_raise(w, ((const SubqueryScan *) plan)->subplan, target_raise_mask);
			break;
		case T_CteScan:
			{
				const PlannedStmt *planned = w->planned;
				const int	id = ((const CteScan *) plan)->ctePlanId;
				const bool	use_memo = w->sub_memo != NULL && (target_raise_mask == 0 || target_raise_mask == w->target_mask);
				const uint8 valid_bit = target_raise_mask == 0 ? 0x10 : 0x01;
				const uint8 raise_bit = target_raise_mask == 0 ? 0x20 : 0x02;

				if (planned == NULL || id < 1 || id > list_length(planned->subplans) || bms_is_member(id, w->visiting))
					return true;
				if (use_memo && (w->sub_memo[id - 1] & valid_bit))
					return (w->sub_memo[id - 1] & raise_bit) != 0;
				w->visiting = bms_add_member(w->visiting, id);
				raises = sift_agg_fuse_plan_may_raise(w, (const Plan *) list_nth(planned->subplans, id - 1), target_raise_mask);
				w->visiting = bms_del_member(w->visiting, id);
				if (use_memo)
					w->sub_memo[id - 1] = (w->sub_memo[id - 1] & ~raise_bit) | valid_bit | (raises ? raise_bit : 0);
				break;
			}
		case T_Append:
			if (SIFT_APPEND_HAS_PART_PRUNE((const Append *) plan))
				return true;
			raises = plan_list_may_raise(w, ((const Append *) plan)->appendplans, target_raise_mask);
			break;
		case T_MergeAppend:
			if (SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *) plan))
				return true;
			raises = merge_append_cols_may_raise((const MergeAppend *) plan) ||
				plan_list_may_raise(w, ((const MergeAppend *) plan)->mergeplans, target_raise_mask);
			break;
		case T_CustomScan:
			{
				const CustomScan *cs = (const CustomScan *) plan;
				const SiftAggFuseArm *arm = find_fuse_arm(w->estate, plan);
				bool		skip_kids = false;
				SiftAggDistinctOn d;

				if (sift_agg_distinct_on(plan, &d))
				{
					raises = plan_expr_unsafe(w, (const Node *) cs->custom_scan_tlist) ||
						cols_may_raise(d.input, d.nkey, d.key_att, d.key_eqop) ||
						cols_may_raise(d.input, d.first.nord, d.first.ord_att, d.first.ord_sortop) ||
						cols_may_raise(d.input, d.first.nsort, d.first.sort_att, d.first.sort_op) ||
						sift_agg_fuse_plan_may_raise(w, d.input, target_raise_mask);
					break;
				}
				if (w->reject_volatile &&
					(!w->allow_cte_subplan ||
					 (cs->scan.scanrelid > 0 && scan_relation_unsafe(w, cs->scan.scanrelid)) ||
					 plan_expr_unsafe(w, (const Node *) cs->custom_exprs) ||
					 sift_agg_packed_has_volatile((Node *) cs->custom_private)))
					return true;
				if (arm != NULL)
					return (arm->raise_mask & ~target_raise_mask) != 0;
				if (plan_expr_unsafe(w, (const Node *) cs->custom_scan_tlist))
					return true;
				if (sift_has_agg_spec(cs) && cs->custom_private != NIL)
					raises = sift_agg_fuse_spec_may_raise(sift_agg_spec_unpack(cs->custom_private, NULL), target_raise_mask, &skip_kids);
				else if (is_two_level_scan(cs))
					raises = two_level_priv_may_raise(cs, target_raise_mask);
				else
					return true;
				if (!raises && !skip_kids)
					raises = plan_list_may_raise(w, cs->custom_plans, target_raise_mask);
				break;
			}
		case T_SeqScan:
			raises = scan_relation_unsafe(w, ((const Scan *) plan)->scanrelid);
			break;
		case T_Material:
		case T_Gather:
		case T_NamedTuplestoreScan:
		case T_WorkTableScan:
			break;
		case T_ModifyTable:
		case T_LockRows:
		case T_ProjectSet:
		case T_TableFuncScan:
		case T_ForeignScan:
		case T_SampleScan:
		default:
			return true;
	}
	return raises || sift_agg_fuse_plan_may_raise(w, plan->lefttree, target_raise_mask) ||
		sift_agg_fuse_plan_may_raise(w, plan->righttree, target_raise_mask);
}

static bool
probed_join_skip_unsafe(PlanRaiseWalk *w, const NestLoop *loop, const struct SiftAggScanSrc *fact)
{
	const Plan *join = &loop->join.plan;
	const Plan *outer = outerPlan(loop);
	const Plan *inner = innerPlan(loop);
	const CustomScan *keys;
	Bitmapset  *params = NULL;
	bool		local_params;

	if (loop->join.jointype != JOIN_INNER || loop->join.joinqual != NIL ||
		join->qual != NIL || join->initPlan != NIL || !agg_node_quiet((Node *) join->targetlist) ||
		outer == NULL || !IsA(outer, CustomScan) || !sift_has_agg_spec((const CustomScan *) outer) ||
		outer->qual != NIL || outer->initPlan != NIL || !bms_is_empty(outer->extParam) ||
		!agg_node_quiet((Node *) outer->targetlist) || inner == NULL)
		return true;
	keys = (const CustomScan *) outer;
	if (keys->custom_private == NIL ||
		sift_agg_packed_has_volatile((Node *) keys->custom_private) ||
		contain_volatile_functions((Node *) keys->custom_exprs) ||
		contain_volatile_functions((Node *) keys->custom_scan_tlist) ||
		plan_list_may_raise(w, keys->custom_plans, 0))
		return true;
	foreach_node(NestLoopParam, p, loop->nestParams)
		if (!agg_node_quiet((Node *) p->paramval))
			return true;
	foreach_node(NestLoopParam, p, loop->nestParams)
		params = bms_add_member(params, p->paramno);
	local_params = bms_is_subset(inner->extParam, params);
	bms_free(params);
	return !local_params || sift_agg_fuse_plan_may_raise(w, inner, 0) ||
		sift_agg_fuse_probe_spec_may_raise(sift_agg_spec_unpack(keys->custom_private, NULL), fact);
}

static bool
lookup_skip_unsafe(PlanRaiseWalk *w, const Plan *plan, bool probed, const struct SiftAggScanSrc *fact)
{
	const Plan *lookup = plan;

	if (!bms_is_empty(plan->extParam))
		return true;
	if (probed)
	{
		while (lookup != NULL && IsA(lookup, SubqueryScan))
		{
			if (lookup->qual != NIL || lookup->initPlan != NIL || !agg_node_quiet((Node *) lookup->targetlist))
				return true;
			lookup = ((const SubqueryScan *) lookup)->subplan;
		}
		if (lookup != NULL && IsA(lookup, NestLoop))
			return probed_join_skip_unsafe(w, (const NestLoop *) lookup, fact);
	}
	return sift_agg_fuse_plan_may_raise(w, plan, 0);
}

bool
agg_lookup_skip_unsafe(const PlanState *state, bool probed, const struct SiftAggScanSrc *fact)
{
	PlanRaiseWalk w = {.planned = state->state->es_plannedstmt,.reject_volatile = true};
	const bool unsafe = lookup_skip_unsafe(&w, state->plan, probed, fact);

	bms_free(w.visiting);
	return unsafe;
}

bool
sift_agg_subplan_is_quiet(const PlannedStmt *planned, const Plan *plan)
{
	PlanRaiseWalk w = {.planned = planned,.reject_volatile = true,.allow_cte_subplan = true,
		.sub_memo = planned != NULL && planned->subplans != NIL ? palloc0(list_length(planned->subplans)) : NULL};
	const bool	quiet = planned != NULL && plan != NULL && bms_is_empty(plan->extParam) &&
		!sift_agg_fuse_plan_may_raise(&w, plan, 0);

	if (w.sub_memo != NULL)
		pfree(w.sub_memo);
	bms_free(w.visiting);
	return quiet;
}

bool
sift_agg_fuse_plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target,
									  uint8 target_raise_mask, bool check_siblings)
{
	if (plan == NULL)
		return false;
	if (plan == target)
		return true;
	if (sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) plan->targetlist) ||
		sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) plan->qual) ||
		(plan->initPlan != NIL && initplans_may_raise(w, plan->initPlan)))
		return false;
	switch (nodeTag(plan))
	{
		case T_Result:
			return ((const Result *) plan)->resconstantqual == NULL &&
				sift_agg_fuse_plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_SubqueryScan:
			return sift_agg_fuse_plan_exec_unconditional(w, ((const SubqueryScan *) plan)->subplan, target,
														 target_raise_mask, check_siblings);
		case T_WindowAgg:
		case T_Agg:
		case T_Sort:
		case T_IncrementalSort:
		case T_Unique:
		case T_GatherMerge:
		case T_Memoize:
		case T_Hash:
			return !single_child_may_raise(w, plan, target_raise_mask) &&
				sift_agg_fuse_plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_Material:
			return sift_agg_fuse_plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_Append:
		case T_MergeAppend:
			{
				const bool	is_append = IsA(plan, Append);
				const List *plans = is_append ? ((const Append *) plan)->appendplans :
					((const MergeAppend *) plan)->mergeplans;

				if (is_append ? SIFT_APPEND_HAS_PART_PRUNE((const Append *) plan) :
					(SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *) plan) ||
					 merge_append_cols_may_raise((const MergeAppend *) plan)))
					return false;
				foreach_ptr(Plan, child, plans)
				{
					if (sift_agg_fuse_plan_exec_unconditional(w, child, target, target_raise_mask, check_siblings))
						return true;
					if (check_siblings && sift_agg_fuse_plan_may_raise(w, child, target_raise_mask))
						return false;
				}
				return false;
			}
		case T_MergeJoin:
		case T_HashJoin:
			{
				const bool	clauses_ok = ((const Join *) plan)->jointype == JOIN_FULL &&
					!sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) ((const Join *) plan)->joinqual) &&
					!(IsA(plan, HashJoin) ? sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->hashclauses) :
					  sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->mergeclauses));

				return clauses_ok &&
					((sift_agg_fuse_plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings) &&
					  (!check_siblings || !sift_agg_fuse_plan_may_raise(w, plan->righttree, target_raise_mask))) ||
					 (sift_agg_fuse_plan_exec_unconditional(w, plan->righttree, target, target_raise_mask, check_siblings) &&
					  (!check_siblings || !sift_agg_fuse_plan_may_raise(w, plan->lefttree, target_raise_mask))));
			}
		case T_CustomScan:
			{
				const CustomScan *cs = (const CustomScan *) plan;

				if (is_two_level_scan(cs))
				{
					const List *dims_priv = list_length(cs->custom_private) >= 5 ? (const List *) list_nth(cs->custom_private, 4) : NIL;
					const List *dims = dims_priv != NIL ? (const List *) linitial(dims_priv) : NIL;
					const int	ndims = list_length(dims);
					const int	narms = list_length(cs->custom_plans) - ndims;

					if (narms < 0)
						return false;
					for (int d = 0; d < ndims; d++)
					{
						const Plan *dim = list_nth(cs->custom_plans, narms + d);
						const List *dm = list_nth_node(List, dims, d);

						if (sift_agg_fuse_plan_exec_unconditional(w, dim, target, target_raise_mask, check_siblings))
							return true;
						if (check_siblings && (sift_agg_fuse_plan_may_raise(w, dim, target_raise_mask) || two_dim_may_raise(dm)))
							return false;
					}
					if (ndims > 0 || narms > 1)
						for (int i = 0; i < narms; i++)
						{
							const Plan *arm = list_nth(cs->custom_plans, i);

							if (i > 0 && check_siblings && two_post_may_raise(cs, dims_priv, target_raise_mask))
								return false;
							if (sift_agg_fuse_plan_exec_unconditional(w, arm, target, target_raise_mask, check_siblings))
								return true;
							if (check_siblings && sift_agg_fuse_plan_may_raise(w, arm, target_raise_mask))
								return false;
						}
				}
				return false;
			}
		default:
			return false;
	}
}
