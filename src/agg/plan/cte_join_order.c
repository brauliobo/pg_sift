#include "postgres.h"

#include "access/transam.h"
#include "catalog/catalog.h"
#include "catalog/pg_am_d.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/fuse/safety_int.h"
#include "agg/jsonb_check.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_join_int.h"
#include "agg/plan/cte_join_order.h"

static inline int
scan_origin(const RangeTblEntry *rte)
{
	return sift_cte_scan_origin_id(rte);
}
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

typedef struct JoinInput
{
	Bitmapset  *scans;
	Bitmapset  *subplans;
	Bitmapset  *raising_ctes;
} JoinInput;

typedef struct JoinOrder
{
	const PlannedStmt *stmt;
	const SiftJoinOrigins *origins;
	int			n_joins;
	List	   *inputs;
	List	   *outer_joins;
	Bitmapset  *root_subplans;
	bool		allow_quiet_gather;
} JoinOrder;

static Index
scan_relid(const Plan *p)
{
	switch (nodeTag(p))
	{
		case T_SeqScan:
		case T_IndexScan:
		case T_IndexOnlyScan:
		case T_BitmapHeapScan:
		case T_TidScan:
		case T_TidRangeScan:
		case T_SubqueryScan:
		case T_CteScan:
		case T_CustomScan:
			return ((const Scan *) p)->scanrelid;
		default:
			return 0;
	}
}

static int
record_scan(const JoinOrder *order, JoinInput *input, Index rti)
{
	const int	id = scan_origin(rt_fetch(rti, order->stmt->rtable));

	if (id >= 0)
		input->scans = bms_add_member(input->scans, id);
	return id;
}

static bool
full_join(const Plan *p)
{
	return (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop)) && ((const Join *) p)->jointype == JOIN_FULL;
}

static bool
serial_plan(const Plan *p)
{
	if (p->parallel_aware || p->async_capable || IsA(p, Gather) || IsA(p, GatherMerge) ||
		IsA(p, WorkTableScan) || IsA(p, ForeignScan))
		return false;
	foreach_node(SubPlan, sp, p->initPlan)
		if (sp->subLinkType != CTE_SUBLINK &&
			!(sp->subLinkType == ANY_SUBLINK && sp->args == NIL && sp->parParam == NIL))
			return false;
	return true;
}

static bool
quiet_plan(const Plan *p)
{
	return agg_node_quiet((Node *) p->qual) && agg_node_quiet((Node *) p->targetlist);
}

static bool
quiet_lookup_plan(const Plan *plan, const JoinOrder *order)
{
	const RangeTblEntry *rte;
	int			id;
	Oid			index = InvalidOid;

	check_stack_depth();
	if (!serial_plan(plan) || plan->initPlan != NIL || !bms_is_empty(plan->extParam) || !quiet_plan(plan))
		return false;
	if (IsA(plan, Material))
		return quiet_lookup_plan(plan->lefttree, order);
	if (IsA(plan, IndexScan))
	{
		const IndexScan *scan = sift_cast_const(IndexScan, plan);

		if (scan->indexqual != NIL || scan->indexorderby != NIL)
			return false;
		index = scan->indexid;
	}
	else if (IsA(plan, IndexOnlyScan))
	{
		const IndexOnlyScan *scan = sift_cast_const(IndexOnlyScan, plan);

		if (scan->indexqual != NIL || scan->indexorderby != NIL)
			return false;
		index = scan->indexid;
	}
	else if (!IsA(plan, SeqScan))
		return false;
	rte = rt_fetch(scan_relid(plan), order->stmt->rtable);
	id = scan_origin(rte);

	return id >= 0 && bms_is_member(id, order->origins->quiet_lookups) &&
		get_rel_relam(rte->relid) == HEAP_TABLE_AM_OID && !agg_rte_raises_itself(rte) &&
		(!OidIsValid(index) || get_rel_relam(index) == BTREE_AM_OID);
}

static bool
quiet_sort(const Sort *sort)
{
	for (int i = 0; i < sort->numCols; i++)
		if (sort->sortOperators[i] >= FirstNormalObjectId ||
			agg_type_user_compared(exprType((Node *) get_tle_by_resno(sort->plan.targetlist, sort->sortColIdx[i])->expr)))
			return false;
	return quiet_plan(&sort->plan);
}

static const Plan *
quiet_wrapper_child(const Plan *p)
{
	if (IsA(p, Sort) && quiet_sort(sift_cast_const(Sort, p)))
		return p->lefttree;
	if (IsA(p, SubqueryScan) && p->qual == NIL && quiet_plan(p))
		return sift_cast_const(SubqueryScan, p)->subplan;
	return NULL;
}

static bool
expr_nonnull(const Node *n, const Plan *input)
{
	check_stack_depth();
	if (IsA(n, Const))
		return !sift_cast_const(Const, n)->constisnull;
	if (IsA(n, RelabelType))
		return expr_nonnull((const Node *) sift_cast_const(RelabelType, n)->arg, input);
	if (IsA(n, CoalesceExpr))
	{
		foreach_ptr(Node, arg, sift_cast_const(CoalesceExpr, n)->args)
			if (expr_nonnull(arg, input))
				return true;
	}
	if (IsA(n, Var) && input != NULL)
	{
		const Var  *v = sift_cast_const(Var, n);
		const TargetEntry *te = v->varattno > 0 ? get_tle_by_resno(input->targetlist, v->varattno) : NULL;

		if (te != NULL)
			return expr_nonnull((Node *) te->expr, quiet_wrapper_child(input));
	}
	return false;
}

static bool
merge_outer_keys_nonnull(const MergeJoin *merge, const Plan *outer)
{
	foreach_node(OpExpr, clause, merge->mergeclauses)
		if (!expr_nonnull(linitial(clause->args), outer))
			return false;
	return true;
}

static bool quiet_plan(const Plan *p);
static bool quiet_sort(const Sort *sort);
static bool inspect_plan_walk(const Plan *p, JoinOrder *order, JoinInput *input, bool quiet_only);
static bool inspect_tree(const Plan *p, JoinOrder *order, bool *drains);

static bool
quiet_nonempty_spine(const Plan *p, JoinOrder *order, JoinInput *input)
{
	check_stack_depth();
	if (p == NULL || !serial_plan(p) || !quiet_plan(p))
		return false;
	if (IsA(p, Sort) && quiet_sort(sift_cast_const(Sort, p)))
		return quiet_nonempty_spine(p->lefttree, order, input);
	if (IsA(p, SubqueryScan))
		return quiet_nonempty_spine(sift_cast_const(SubqueryScan, p)->subplan, order, input);
	if (IsA(p, Result) && sift_cast_const(Result, p)->resconstantqual == NULL)
		return quiet_nonempty_spine(p->lefttree, order, input);
	if (IsA(p, CteScan))
	{
		const Index	rti = scan_relid(p);
		const int	id = scan_origin(rt_fetch(rti, order->stmt->rtable));
		const ScanOrigin *origin = id >= 0 ? list_nth(order->origins->scans, id) : NULL;

		if (origin == NULL || origin->cte == NULL ||
			!bms_is_member(origin->cte_id, order->origins->nonempty_quiet_ctes))
			return false;
		record_scan(order, input, rti);
		input->subplans = bms_add_member(input->subplans, sift_cast_const(CteScan, p)->ctePlanId);
		return true;
	}
	return false;
}

static bool
agg_sorted_drains_ok(const Plan *p)
{
	const Agg  *agg = sift_cast_const(Agg, p);

	if (agg->aggstrategy != AGG_SORTED || agg->groupingSets != NIL || !agg_node_quiet((Node *) p->qual) ||
		contain_volatile_functions((Node *) p->targetlist) || contain_subplans((Node *) p->targetlist))
		return false;
	foreach_node(TargetEntry, te, p->targetlist)
		if (!contain_agg_clause((Node *) te->expr) && !agg_node_quiet((Node *) te->expr))
			return false;
	return true;
}

static bool
incremental_merge_drains(const Plan *p, JoinOrder *order, JoinInput *input)
{
	check_stack_depth();
	if (p == NULL || !serial_plan(p))
		return false;
	if (IsA(p, Agg))
		return agg_sorted_drains_ok(p) && incremental_merge_drains(p->lefttree, order, input);
	if (!quiet_plan(p))
		return false;
	if (IsA(p, IncrementalSort) && quiet_sort(&sift_cast_const(IncrementalSort, p)->sort))
		return incremental_merge_drains(p->lefttree, order, input);
	if (IsA(p, SubqueryScan))
		return incremental_merge_drains(sift_cast_const(SubqueryScan, p)->subplan, order, input);
	if (IsA(p, Result) && sift_cast_const(Result, p)->resconstantqual == NULL)
		return incremental_merge_drains(p->lefttree, order, input);
	if (IsA(p, MergeJoin) && ((const Join *) p)->jointype == JOIN_LEFT)
	{
		const MergeJoin *mj = sift_cast_const(MergeJoin, p);
		const Plan *right = mj->join.plan.righttree;
		const Plan *blocking = right;
		while (blocking != NULL && IsA(blocking, Material) && serial_plan(blocking) && quiet_plan(blocking))
			blocking = blocking->lefttree;

		return agg_node_quiet((Node *) mj->mergeclauses) &&
			agg_node_quiet((Node *) mj->join.joinqual) &&
			quiet_nonempty_spine(mj->join.plan.lefttree, order, input) &&
			blocking != NULL && serial_plan(blocking) &&
			((IsA(blocking, Sort) && quiet_sort(sift_cast_const(Sort, blocking))) ||
			 (IsA(blocking, Agg) && sift_cast_const(Agg, blocking)->aggstrategy == AGG_PLAIN &&
			  sift_cast_const(Agg, blocking)->groupingSets == NIL)) &&
			inspect_plan_walk(right, order, input, false);
	}
	return false;
}

static bool
inspect_join(const Join *join, JoinOrder *order, bool *drains)
{
	const Plan *outer = join->plan.lefttree;
	const Plan *inner = join->plan.righttree;
	bool		outer_drains, inner_drains;

	if (!quiet_plan(&join->plan) || !agg_node_quiet((Node *) join->joinqual))
		return false;
	order->n_joins++;
	if (IsA(join, HashJoin) && IsA(inner, Hash))
	{
		const HashJoin *hash = sift_cast_const(HashJoin, join);

		if (!serial_plan(inner) || inner->initPlan != NIL || !quiet_plan(inner) ||
			!agg_node_quiet((Node *) sift_cast_const(Hash, inner)->hashkeys) ||
			!agg_node_quiet((Node *) hash->hashclauses) || !agg_node_quiet((Node *) hash->hashkeys) ||
			!inspect_tree(inner->lefttree, order, &inner_drains) || !inspect_tree(outer, order, &outer_drains))
			return false;
		*drains = outer_drains;
		return true;
	}
	if (IsA(join, MergeJoin))
	{
		const MergeJoin *merge = sift_cast_const(MergeJoin, join);

		if (!agg_node_quiet((Node *) merge->mergeclauses) ||
			!inspect_tree(outer, order, &outer_drains) || !outer_drains ||
			!inspect_tree(inner, order, &inner_drains))
			return false;
		/* An unmatched NULL outer key can be emitted before the first inner pull. */
		*drains = inner_drains && merge_outer_keys_nonnull(merge, outer);
		return true;
	}
	return false;
}

static bool
inspect_tree(const Plan *p, JoinOrder *order, bool *drains)
{
	const Plan *child;
	JoinInput  *input;

	check_stack_depth();
	if (!serial_plan(p))
		return false;
	if (full_join(p))
		return inspect_join((const Join *) p, order, drains);
	child = quiet_wrapper_child(p);
	if (child != NULL)
	{
		const int	before = list_length(order->inputs);

		if (!inspect_tree(child, order, drains))
			return false;
		if (IsA(p, Sort))
			*drains = true;
		else if (list_length(order->inputs) == before + 1)
			record_scan(order, llast(order->inputs), sift_cast_const(SubqueryScan, p)->scan.scanrelid);
		return true;
	}
	if (IsA(p, IncrementalSort) && quiet_sort(&sift_cast_const(IncrementalSort, p)->sort))
	{
		input = palloc0(sizeof(*input));
		if (!incremental_merge_drains(p, order, input))
			return false;
		*drains = true;
		order->inputs = lappend(order->inputs, input);
		return true;
	}
	*drains = IsA(p, Agg) && sift_cast_const(Agg, p)->aggstrategy == AGG_PLAIN && sift_cast_const(Agg, p)->groupingSets == NIL;
	input = palloc0(sizeof(*input));
	order->inputs = lappend(order->inputs, input);
	return inspect_plan_walk(p, order, input, false);
}

typedef struct ExprSubplanWalk
{
	Bitmapset  *ids;
} ExprSubplanWalk;

static bool
collect_expr_subplans(Node *n, ExprSubplanWalk *w)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubPlan))
	{
		w->ids = bms_add_member(w->ids, ((const SubPlan *) n)->plan_id);
		return false;
	}
	if (IsA(n, AlternativeSubPlan))
	{
		foreach_node(SubPlan, sp, ((const AlternativeSubPlan *) n)->subplans)
			w->ids = bms_add_member(w->ids, sp->plan_id);
		return false;
	}
	return expression_tree_walker(n, collect_expr_subplans, w);
}

static bool
walk_plan_subplans(const Plan *p, JoinOrder *order, JoinInput *input, bool quiet_only)
{
	ExprSubplanWalk sw = {0};
	int			id = -1;

	collect_expr_subplans((Node *) p->qual, &sw);
	collect_expr_subplans((Node *) p->targetlist, &sw);
	if (IsA(p, CustomScan))
		collect_expr_subplans((Node *) sift_cast_const(CustomScan, p)->custom_exprs, &sw);
	else if (IsA(p, NestLoop) || IsA(p, MergeJoin) || IsA(p, HashJoin))
		collect_expr_subplans((Node *) ((const Join *) p)->joinqual, &sw);
	while ((id = bms_next_member(sw.ids, id)) >= 0)
	{
		if (input != NULL && id >= 1 && id <= list_length(order->stmt->subplans) &&
			!bms_is_member(id, input->subplans))
		{
			input->subplans = bms_add_member(input->subplans, id);
			if (!inspect_plan_walk(list_nth(order->stmt->subplans, id - 1), order, input, quiet_only))
			{
				bms_free(sw.ids);
				return false;
			}
		}
		else if (input == NULL && !bms_is_member(id, order->root_subplans))
		{
			if (id < 1 || id > list_length(order->stmt->subplans) ||
				!inspect_plan_walk(list_nth(order->stmt->subplans, id - 1), order, NULL, true))
			{
				bms_free(sw.ids);
				return false;
			}
		}
	}
	bms_free(sw.ids);
	return true;
}

static bool
inspect_plan_walk(const Plan *p, JoinOrder *order, JoinInput *input, bool quiet_only)
{
	Index		rti;
	List	   *children = NIL;

	if (p == NULL)
		return true;
	check_stack_depth();
	if ((IsA(p, Gather) || IsA(p, GatherMerge)) && order->allow_quiet_gather &&
		p->initPlan == NIL && quiet_plan(p))
		return inspect_plan_walk(p->lefttree, order, input, true);
	if (quiet_only)
	{
		if (full_join(p) || IsA(p, WorkTableScan) || IsA(p, ForeignScan) || !quiet_plan(p))
			return false;
		if (!serial_plan(p) &&
			!(order->allow_quiet_gather && (IsA(p, Gather) || IsA(p, GatherMerge) || p->parallel_aware)))
			return false;
		foreach_node(SubPlan, sp, p->initPlan)
			if (sp->subLinkType != CTE_SUBLINK)
				return false;
	}
	else if (!serial_plan(p) || full_join(p))
		return false;
	rti = scan_relid(p);
	if (IsA(p, CteScan))
	{
		const int	plan_id = sift_cast_const(CteScan, p)->ctePlanId;
		const int	id = input != NULL ? record_scan(order, input, rti)
									   : scan_origin(rt_fetch(rti, order->stmt->rtable));
		const ScanOrigin *origin = id >= 0 ? list_nth(order->origins->scans, id) : NULL;

		const Plan *subplan = plan_id >= 1 && plan_id <= list_length(order->stmt->subplans) ?
			list_nth(order->stmt->subplans, plan_id - 1) : NULL;
		bool		cte_raises;

		if (input == NULL && bms_is_member(plan_id, order->root_subplans))
			return true;
		if (origin == NULL || origin->cte == NULL || subplan == NULL)
			return false;
		cte_raises = bms_is_member(origin->cte_id, order->origins->raising_ctes) &&
			!sift_agg_subplan_is_quiet(order->stmt, subplan);
		if (quiet_only && cte_raises)
			return false;
		if (input != NULL)
		{
			if (!bms_is_member(plan_id, input->subplans))
			{
				if (cte_raises)
					input->raising_ctes = bms_add_member(input->raising_ctes, origin->cte_id);
				input->subplans = bms_add_member(input->subplans, plan_id);
				return inspect_plan_walk(subplan, order, input, quiet_only);
			}
			return true;
		}
		return inspect_plan_walk(subplan, order, NULL, true);
	}
	if (rti > 0)
	{
		const int	id = input != NULL ? record_scan(order, input, rti)
									   : scan_origin(rt_fetch(rti, order->stmt->rtable));
		const ScanOrigin *origin = id >= 0 ? list_nth(order->origins->scans, id) : NULL;

		if (quiet_only && origin != NULL && agg_rte_raises_itself(origin->rte))
			return false;
	}
	if (IsA(p, SubqueryScan))
		return inspect_plan_walk(sift_cast_const(SubqueryScan, p)->subplan, order, input, quiet_only);
	if (IsA(p, CustomScan))
	{
		const CustomScan *cs = sift_cast_const(CustomScan, p);
		int			r = -1;

		if (input != NULL)
			while ((r = bms_next_member(cs->custom_relids, r)) >= 0)
				record_scan(order, input, (Index) r);
		children = cs->custom_plans;
	}
	else if (IsA(p, Append))
		children = sift_cast_const(Append, p)->appendplans;
	else if (IsA(p, MergeAppend))
		children = sift_cast_const(MergeAppend, p)->mergeplans;
	else if (IsA(p, BitmapAnd))
		children = sift_cast_const(BitmapAnd, p)->bitmapplans;
	else if (IsA(p, BitmapOr))
		children = sift_cast_const(BitmapOr, p)->bitmapplans;
	foreach_node(SubPlan, sp, p->initPlan)
	{
		if (input != NULL && sp->plan_id >= 1 && sp->plan_id <= list_length(order->stmt->subplans) &&
			!bms_is_member(sp->plan_id, input->subplans))
		{
			input->subplans = bms_add_member(input->subplans, sp->plan_id);
			if (!inspect_plan_walk(list_nth(order->stmt->subplans, sp->plan_id - 1), order, input, quiet_only))
				return false;
		}
		else if (input == NULL && !bms_is_member(sp->plan_id, order->root_subplans))
		{
			if (sp->plan_id < 1 || sp->plan_id > list_length(order->stmt->subplans) ||
				!inspect_plan_walk(list_nth(order->stmt->subplans, sp->plan_id - 1), order, NULL, true))
				return false;
		}
	}
	if (!walk_plan_subplans(p, order, input, quiet_only))
		return false;
	foreach_ptr(Plan, child, children)
		if (!inspect_plan_walk(child, order, input, quiet_only))
			return false;
	return inspect_plan_walk(p->lefttree, order, input, quiet_only) &&
		inspect_plan_walk(p->righttree, order, input, quiet_only);
}

static bool
root_outer_node_ok(const Plan *p)
{
	return serial_plan(p) && !contain_volatile_functions((Node *) p->qual) &&
		!contain_subplans((Node *) p->qual) && !contain_volatile_functions((Node *) p->targetlist) &&
		!contain_subplans((Node *) p->targetlist);
}

static bool
root_side_uses_root_ctes(const Plan *p, const JoinOrder *order, bool allow_cte_raises)
{
	if (p == NULL)
		return true;
	check_stack_depth();
	if (full_join(p) || !(allow_cte_raises ? root_outer_node_ok(p) : (serial_plan(p) && quiet_plan(p))))
		return false;
	if (IsA(p, CteScan))
	{
		const int	plan_id = sift_cast_const(CteScan, p)->ctePlanId;
		const int	id = scan_origin(rt_fetch(scan_relid(p), order->stmt->rtable));
		const ScanOrigin *origin = id >= 0 ? list_nth(order->origins->scans, id) : NULL;

		if (bms_is_member(plan_id, order->root_subplans))
			return true;
		if (origin == NULL || origin->cte == NULL ||
			plan_id < 1 || plan_id > list_length(order->stmt->subplans))
			return false;
		if (!bms_is_member(origin->cte_id, order->origins->raising_ctes))
			return inspect_plan_walk(list_nth(order->stmt->subplans, plan_id - 1),
									 unconstify(JoinOrder *, order), NULL, true);
		return allow_cte_raises &&
			root_side_uses_root_ctes(list_nth(order->stmt->subplans, plan_id - 1), order, true);
	}
	if (IsA(p, SubqueryScan))
		return root_side_uses_root_ctes(sift_cast_const(SubqueryScan, p)->subplan, order, allow_cte_raises);
	if (IsA(p, Result) && sift_cast_const(Result, p)->resconstantqual != NULL)
		return false;
	if (IsA(p, Hash) || IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Material) || IsA(p, Agg) ||
		IsA(p, WindowAgg) || IsA(p, Result) || IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop))
		return root_side_uses_root_ctes(p->lefttree, order, allow_cte_raises) &&
			root_side_uses_root_ctes(p->righttree, order, allow_cte_raises);
	return false;
}

static bool inspect_root(const Plan *p, JoinOrder *order, bool needs_sort, bool *via_cte_out);

static bool
inspect_outer_join(const Join *join, JoinOrder *order, bool *via_cte_out)
{
	const Plan *p = &join->plan;
	const bool	is_hash = IsA(p, HashJoin), right_hash = p->righttree != NULL && IsA(p->righttree, Hash);
	const Plan *left = p->lefttree, *right = right_hash ? p->righttree->lefttree : p->righttree;
	const JoinType jt = join->jointype;
	const bool	raises = !quiet_plan(p) || !agg_node_quiet((Node *) join->joinqual);
	const int	n_joins = order->n_joins, n_inputs = list_length(order->inputs);
	const int	n_outer = list_length(order->outer_joins);
	Bitmapset  *root = bms_copy(order->root_subplans);

	if (jt == JOIN_FULL)
	{
		bool		drains;

		if (inspect_join(join, order, &drains))
		{
			bms_free(root);
			return true;
		}
		order->n_joins = n_joins;
		order->inputs = list_truncate(order->inputs, n_inputs);
	}
	if (root_outer_node_ok(p) && !contain_volatile_functions((Node *) join->joinqual) &&
		!contain_subplans((Node *) join->joinqual))
		for (int side = 0; side < 2; side++)
		{
			const Plan *sibling = side == 0 ? p->righttree : left;
			bool		via_cte = false;

			if ((side == 0 && jt != JOIN_LEFT && jt != JOIN_INNER && jt != JOIN_FULL) ||
				(side == 1 && ((jt != JOIN_RIGHT && jt != JOIN_INNER && jt != JOIN_FULL) || (is_hash && !right_hash))))
				continue;
			if (inspect_root(side == 0 ? left : right, order, false, &via_cte) &&
				(!raises || via_cte) && root_side_uses_root_ctes(sibling, order, via_cte))
			{
				if (raises || !root_side_uses_root_ctes(sibling, order, false))
					order->outer_joins = lappend(order->outer_joins, list_make3_int(nodeTag(p), jt, side));
				if (via_cte_out != NULL)
					*via_cte_out = via_cte;
				bms_free(root);
				return true;
			}
			order->n_joins = n_joins;
			order->inputs = list_truncate(order->inputs, n_inputs);
			order->outer_joins = list_truncate(order->outer_joins, n_outer);
			bms_free(order->root_subplans);
			order->root_subplans = bms_copy(root);
		}
	bms_free(root);
	return false;
}

static bool
inspect_root(const Plan *p, JoinOrder *order, bool needs_sort, bool *via_cte_out)
{
	check_stack_depth();
	if (via_cte_out != NULL)
		*via_cte_out = false;
	if (p == NULL || !serial_plan(p))
		return false;
	if (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop))
		return !needs_sort && inspect_outer_join((const Join *) p, order, via_cte_out);
	if (IsA(p, CteScan))
	{
		const int	plan_id = sift_cast_const(CteScan, p)->ctePlanId;

		if (!needs_sort && plan_id >= 1 && plan_id <= list_length(order->stmt->subplans) &&
			!bms_is_member(plan_id, order->root_subplans))
		{
			bool		dummy = false;

			order->root_subplans = bms_add_member(order->root_subplans, plan_id);
			if (inspect_root(list_nth(order->stmt->subplans, plan_id - 1), order, false, &dummy))
			{
				if (via_cte_out != NULL)
					*via_cte_out = true;
				return true;
			}
		}
		return false;
	}
	if (IsA(p, Sort) && quiet_sort(sift_cast_const(Sort, p)))
		return inspect_root(p->lefttree, order, false, via_cte_out);
	if (IsA(p, IncrementalSort) && quiet_sort(&sift_cast_const(IncrementalSort, p)->sort))
		return inspect_root(p->lefttree, order, true, via_cte_out);
	if (IsA(p, SubqueryScan))
	{
		bool		via_cte = false;
		const bool	ok = inspect_root(sift_cast_const(SubqueryScan, p)->subplan, order,
										  needs_sort || p->qual != NIL || !quiet_plan(p), &via_cte);

		if (via_cte_out != NULL)
			*via_cte_out = via_cte;
		return ok;
	}
	if (IsA(p, Result) && sift_cast_const(Result, p)->resconstantqual == NULL)
	{
		bool		via_cte = false;
		const bool	ok = inspect_root(p->lefttree, order,
										  needs_sort || p->qual != NIL || !quiet_plan(p), &via_cte);

		if (via_cte_out != NULL)
			*via_cte_out = via_cte;
		return ok;
	}
	if (IsA(p, WindowAgg))
	{
		const WindowAgg *win = sift_cast_const(WindowAgg, p);

		/* A sort below the window consumes the join before window expressions run. */
		return win->startOffset == NULL && win->endOffset == NULL && inspect_root(p->lefttree, order, true, NULL);
	}
	return false;
}

static void
collect_used_subplans_plan(const Plan *p, const PlannedStmt *stmt, Bitmapset **used)
{
	ExprSubplanWalk sw = {0};
	List	   *children = NIL;
	int			id = -1;

	if (p == NULL)
		return;
	check_stack_depth();
	collect_expr_subplans((Node *) p->qual, &sw);
	collect_expr_subplans((Node *) p->targetlist, &sw);
	foreach_node(SubPlan, sp, p->initPlan)
		sw.ids = bms_add_member(sw.ids, sp->plan_id);
	if (IsA(p, CteScan))
		sw.ids = bms_add_member(sw.ids, sift_cast_const(CteScan, p)->ctePlanId);
	if (IsA(p, SubqueryScan))
		collect_used_subplans_plan(sift_cast_const(SubqueryScan, p)->subplan, stmt, used);
	if (IsA(p, CustomScan))
	{
		const CustomScan *cs = sift_cast_const(CustomScan, p);

		collect_expr_subplans((Node *) cs->custom_exprs, &sw);
		children = cs->custom_plans;
	}
	else if (IsA(p, Append))
		children = sift_cast_const(Append, p)->appendplans;
	else if (IsA(p, MergeAppend))
		children = sift_cast_const(MergeAppend, p)->mergeplans;
	else if (IsA(p, BitmapAnd))
		children = sift_cast_const(BitmapAnd, p)->bitmapplans;
	else if (IsA(p, BitmapOr))
		children = sift_cast_const(BitmapOr, p)->bitmapplans;
	else if (IsA(p, NestLoop) || IsA(p, MergeJoin) || IsA(p, HashJoin))
		collect_expr_subplans((Node *) ((const Join *) p)->joinqual, &sw);
	while ((id = bms_next_member(sw.ids, id)) >= 0)
		if (id >= 1 && id <= list_length(stmt->subplans) && !bms_is_member(id, *used))
		{
			*used = bms_add_member(*used, id);
			collect_used_subplans_plan(list_nth(stmt->subplans, id - 1), stmt, used);
		}
	bms_free(sw.ids);
	foreach_ptr(Plan, child, children)
		collect_used_subplans_plan(child, stmt, used);
	collect_used_subplans_plan(p->lefttree, stmt, used);
	collect_used_subplans_plan(p->righttree, stmt, used);
}

static bool
inspect_order(JoinOrder *order)
{
	Bitmapset  *subplans = NULL, *raising_ctes = NULL, *used_subplans = NULL;
	bool		via_cte = false;

	if (!inspect_root(order->stmt->planTree, order, false, &via_cte) || order->n_joins < 1 ||
		list_length(order->inputs) != order->n_joins + 1)
		return false;
	foreach_ptr(JoinInput, input, order->inputs)
	{
		if (bms_overlap(raising_ctes, input->raising_ctes))
			return false;
		raising_ctes = bms_add_members(raising_ctes, input->raising_ctes);
		subplans = bms_add_members(subplans, input->subplans);
	}
	subplans = bms_add_members(subplans, order->root_subplans);
	collect_used_subplans_plan(order->stmt->planTree, order->stmt, &used_subplans);
	foreach_ptr(Plan, sub, order->stmt->subplans)
	{
		const int	id = foreach_current_index(sub) + 1;

		if (bms_is_member(id, used_subplans) && !bms_is_member(id, subplans) &&
			!quiet_lookup_plan(sub, order) && !root_side_uses_root_ctes(sub, order, via_cte))
		{
			bms_free(used_subplans);
			return false;
		}
	}
	bms_free(used_subplans);
	return true;
}

static bool
join_inputs_match_pair(const JoinInput *x, const JoinInput *x_other, const JoinInput *y, const JoinInput *y_other)
{
	Bitmapset  *plain_only = bms_difference(x->scans, x_other->scans);
	Bitmapset  *rewritten_only = bms_difference(y->scans, y_other->scans);
	const bool	ok = bms_overlap(plain_only, rewritten_only) && !bms_overlap(plain_only, y_other->scans) &&
		!bms_overlap(x->raising_ctes, y_other->raising_ctes);

	bms_free(plain_only);
	bms_free(rewritten_only);
	return ok;
}

bool
sift_cte_same_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins)
{
	JoinOrder	a = {.stmt = plain,.origins = origins,.allow_quiet_gather = true};
	JoinOrder	b = {.stmt = rewritten,.origins = origins,.allow_quiet_gather = false};
	ListCell   *ac, *bc;

	if (origins == NULL || !inspect_order(&a) || !inspect_order(&b) || list_length(a.inputs) != list_length(b.inputs) ||
		!equal(a.outer_joins, b.outer_joins))
		return false;
	forboth(ac, a.inputs, bc, b.inputs)
	{
		const JoinInput *x = lfirst(ac), *y = lfirst(bc);
		Bitmapset  *a_other_scans = NULL, *b_other_scans = NULL, *b_other_raising = NULL;
		ListCell   *aj, *bj;
		bool		ok;

		forboth(aj, a.inputs, bj, b.inputs)
		{
			const JoinInput *ax = lfirst(aj), *by = lfirst(bj);

			if (aj == ac)
				continue;
			a_other_scans = bms_add_members(a_other_scans, ax->scans);
			b_other_scans = bms_add_members(b_other_scans, by->scans);
			b_other_raising = bms_add_members(b_other_raising, by->raising_ctes);
		}
		{
			const JoinInput xo = {.scans = a_other_scans};
			const JoinInput yo = {.scans = b_other_scans,.raising_ctes = b_other_raising};

			ok = join_inputs_match_pair(x, &xo, y, &yo);
		}
		bms_free(a_other_scans); bms_free(b_other_scans); bms_free(b_other_raising);
		if (!ok)
		{
			return false;
		}
	}
	return true;
}

bool
sift_cte_swapped_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins)
{
	JoinOrder	a = {.stmt = plain,.origins = origins,.allow_quiet_gather = true};
	JoinOrder	b = {.stmt = rewritten,.origins = origins,.allow_quiet_gather = false};

	if (origins == NULL || !inspect_order(&a) || !inspect_order(&b) ||
		list_length(a.inputs) != 2 || list_length(b.inputs) != 2 || !equal(a.outer_joins, b.outer_joins))
		return false;
	return join_inputs_match_pair(linitial(a.inputs), lsecond(a.inputs), lsecond(b.inputs), linitial(b.inputs)) &&
		join_inputs_match_pair(lsecond(a.inputs), linitial(a.inputs), linitial(b.inputs), lsecond(b.inputs));
}

bool
sift_cte_inspect_two_inputs(const PlannedStmt *plain, const SiftJoinOrigins *origins,
							Bitmapset **outer_only, Bitmapset **inner_only)
{
	JoinOrder	a = {.stmt = plain,.origins = origins,.allow_quiet_gather = true};
	const JoinInput *x0, *x1;

	if (origins == NULL || !inspect_order(&a) || list_length(a.inputs) != 2)
		return false;
	x0 = linitial(a.inputs);
	x1 = lsecond(a.inputs);
	*outer_only = bms_difference(x0->scans, x1->scans);
	*inner_only = bms_difference(x1->scans, x0->scans);
	return true;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_unmapped_cte_scan);
Datum
sift_test_unmapped_cte_scan(PG_FUNCTION_ARGS)
{
	SiftJoinOrigins origins = {0};
	CteScan    *scan = makeNode(CteScan);
	PlannedStmt *stmt = makeNode(PlannedStmt);
	JoinOrder	order = {.stmt = stmt,.origins = &origins};

	scan->scan.scanrelid = scan->ctePlanId = 1;
	stmt->rtable = list_make1(makeNode(RangeTblEntry));
	stmt->subplans = list_make1(makeNode(Result));
	PG_RETURN_BOOL(!inspect_plan_walk(&scan->scan.plan, &order, NULL, true));
}
#endif
