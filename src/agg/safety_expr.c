/*
 * agg/safety_expr.c - expression strictness, nullability, and initplan helpers of agg/safety.h.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/restrictinfo.h"

#include "agg/agg.h"
#include "agg/safety.h"

/* a column of the query, read directly or by a placeholder: contain_var_clause takes every placeholder for one, whatever it computes */
static bool
column_walker(Node *n, void *context)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Var) ? ((Var *) n)->varlevelsup == 0 : expression_tree_walker(n, column_walker, context);
}

bool
agg_node_null_on_null(Node *n)
{
	return column_walker(n, NULL) && !agg_node_nonstrict(n);
}

bool
agg_rinfos_may_raise(const List *rinfos)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && agg_node_may_raise((Node *) ri->clause);
	return raises;
}

bool
agg_planned_qual_may_raise(PlannerInfo *root, Node *n)
{
	return agg_planned_expr_may_raise_after(root, n, NULL);
}

bool
agg_planned_rinfos_may_raise(PlannerInfo *root, const List *rinfos)
{
	List	   *clauses = NIL;

	foreach_node(RestrictInfo, ri, rinfos)
		if (!ri->pseudoconstant)
			clauses = lappend(clauses, ri->clause);
	return clauses != NIL && agg_planned_qual_may_raise(root, (Node *) clauses);
}

SubPlan *
initplan_of(PlannerInfo *root, const Param *prm)
{
	foreach_ptr(SubPlan, sp, root->init_plans)
		if (list_member_int(sp->setParam, prm->paramid))
			return sp;
	return NULL;
}
