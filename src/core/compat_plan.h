#ifndef SIFT_COMPAT_PLAN_H
#define SIFT_COMPAT_PLAN_H

#include "nodes/extensible.h"
#include "nodes/plannodes.h"
#include "optimizer/cost.h"

/*
 * The nodes of a plan that an enable_ setting disabled, and its cost, so that plans are ranked alike on every major: 18 counts the nodes apart from the cost. 17 has
 * disable_cost in the cost of each, which a nested loop multiplies by the rows of its outer side, so the nodes are counted in the tree: a leaf that carries the penalty in
 * its startup cost (a scan whose enable_ is off, or a path made to lose), a bitmap heap scan (it has the index scan below), a join or a sort whose enable_ is off. The cost of 17 is the plan's own, as PostgreSQL ranks it.
 */
#if PG_VERSION_NUM >= 180000
static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return plan->disabled_nodes;
}
#else
/* The plans below a node besides its left and right trees */
static inline List *
sift_plan_kids(const Plan *plan)
{
	switch (nodeTag(plan))
	{
		case T_Append:
			return ((const Append *) plan)->appendplans;
		case T_MergeAppend:
			return ((const MergeAppend *) plan)->mergeplans;
		case T_BitmapAnd:
			return ((const BitmapAnd *) plan)->bitmapplans;
		case T_BitmapOr:
			return ((const BitmapOr *) plan)->bitmapplans;
		case T_CustomScan:
			return ((const CustomScan *) plan)->custom_plans;
		case T_SubqueryScan:
			return list_make1(((const SubqueryScan *) plan)->subplan);
		default:
			return NIL;
	}
}

static inline bool
sift_node_disabled(const Plan *plan, const List *kids)
{
	switch (nodeTag(plan))
	{
		case T_NestLoop:
			return !enable_nestloop;
		case T_MergeJoin:
			return !enable_mergejoin;
		case T_HashJoin:
			return !enable_hashjoin;
		case T_Sort:
			return !enable_sort && plan->startup_cost >= disable_cost;
		case T_IncrementalSort:
			return !enable_incremental_sort || (!enable_sort && plan->startup_cost >= disable_cost);
		case T_BitmapHeapScan:
			return !enable_bitmapscan;
		case T_CustomScan:
			if (strcmp(((const CustomScan *) plan)->methods->CustomName, "Sift Hash Join") == 0)
				return !enable_hashjoin;
			return kids == NIL && plan->startup_cost >= disable_cost;
		default:
			return plan->lefttree == NULL && plan->righttree == NULL && kids == NIL && plan->startup_cost >= disable_cost;
	}
}

static inline int
sift_nodes_disabled(const Plan *plan)
{
	List	   *kids = sift_plan_kids(plan);
	int			nodes = sift_node_disabled(plan, kids);
	ListCell   *lc;

	if (plan->lefttree)
		nodes += sift_nodes_disabled(plan->lefttree);
	if (plan->righttree)
		nodes += sift_nodes_disabled(plan->righttree);
	foreach(lc, kids)
		nodes += sift_nodes_disabled((const Plan *) lfirst(lc));
	return nodes;
}

static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return sift_nodes_disabled(plan);
}
#endif

#endif
