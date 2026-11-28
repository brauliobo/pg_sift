/*
 * agg/plan/factor.c - factor a statement-constant multiplier out of an exact, bounded numeric sum.
 * An infinite multiplier needs the sign of each row: summing mixed signs first loses the NaN
 * from adding opposite infinities. Bounded numeric operands also keep each product exact.
 * A NULL multiplier yields NULL, and a NaN in either operand still makes a nonempty sum NaN.
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"

#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"

/* a sub-select or a parameter of the statement (a value it asks once, not a constant the planner folds), and no sub-select that can give more than one row */
static bool
asked_walker(Node *n, int *asked)
{
	if (n == NULL || IsA(n, Query))
		return false;
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;
		const Query *s = (const Query *) sl->subselect;

		if (sl->subLinkType != EXPR_SUBLINK || !s->hasAggs || s->groupClause != NIL || s->groupingSets != NIL || s->havingQual != NULL || s->hasTargetSRFs ||
			s->setOperations != NULL)
			return true;
		(*asked)++;
	}
	*asked += IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN;
	return expression_tree_walker(n, asked_walker, asked);
}

/* the same for every row of the query: asked once, no column or aggregate of the query, nothing volatile or that may raise */
static bool
same_for_every_row(Node *n)
{
	int			asked = 0;

	return !asked_walker(n, &asked) && asked > 0 && !contain_vars_of_level(n, 0) && !contain_aggs_of_level(n, 0) && !contain_volatile_functions(n) && !agg_node_may_raise(n);
}

/* Numeric typmods exclude infinities and bound scale and magnitude. */
static bool
bounded_column(Node *n)
{
	return IsA(n, Var) && exprType(n) == NUMERICOID && exprTypmod(n) >= VARHDRSZ;
}

static bool
bounded_numeric(Node *n)
{
	if (IsA(n, FuncExpr))
	{
		Oid			f = ((FuncExpr *) n)->funcid;

		return f == F_NUMERIC_INT2 || f == F_NUMERIC_INT4 || f == F_NUMERIC_INT8;
	}
	if (IsA(n, SubLink) && ((SubLink *) n)->subLinkType == EXPR_SUBLINK)
	{
		Query	   *q = castNode(Query, ((SubLink *) n)->subselect);

		Assert(q->targetList != NIL);
		return bounded_numeric((Node *) linitial_node(TargetEntry, q->targetList)->expr);
	}
	if (IsA(n, Aggref) && ((Aggref *) n)->aggfnoid == F_SUM_NUMERIC)
		return bounded_column((Node *) linitial_node(TargetEntry, ((Aggref *) n)->args)->expr);
	return bounded_column(n);
}

/* the factor of `sum(column * factor)` (either side), NULL for any other aggregate */
static Node *
factor_of(const Aggref *a, OpExpr **mul, Node **column)
{
	Node	   *l,
			   *r;

	if (a->aggfnoid != F_SUM_NUMERIC || a->agglevelsup != 0 || a->aggdistinct != NIL || a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL ||
		!IsA(linitial_node(TargetEntry, a->args)->expr, OpExpr))
		return NULL;
	*mul = (OpExpr *) linitial_node(TargetEntry, a->args)->expr;
	set_opfuncid(*mul);
	if ((*mul)->opfuncid != F_NUMERIC_MUL)
		return NULL;
	l = linitial((*mul)->args);
	r = lsecond((*mul)->args);
	if (!bounded_numeric(l) || !bounded_numeric(r))
		return NULL;
	*column = same_for_every_row(r) && contain_vars_of_level(l, 0) ? l : same_for_every_row(l) && contain_vars_of_level(r, 0) ? r : NULL;
	return *column == NULL ? NULL : *column == l ? r : l;
}

static Node *
factor_mutator(Node *n, bool *changed)
{
	OpExpr	   *mul,
			   *product;
	Node	   *column,
			   *factor;
	Aggref	   *sum;

	if (n == NULL || IsA(n, Query))
		return n;
	if (!IsA(n, Aggref) || (factor = factor_of((Aggref *) n, &mul, &column)) == NULL)
		return expression_tree_mutator(n, factor_mutator, changed);
	*changed = true;
	sum = copyObject((Aggref *) n);
	linitial_node(TargetEntry, sum->args)->expr = (Expr *) copyObject(column);
	product = copyObject(mul);
	product->args = column == linitial(mul->args) ? list_make2(sum, copyObject(factor)) : list_make2(copyObject(factor), sum);
	return (Node *) product;
}

static bool
factor_walker(Node *n, void *cx)
{
	OpExpr	   *mul;
	Node	   *column;

	if (n == NULL || IsA(n, Query))
		return false;
	return (IsA(n, Aggref) && factor_of((Aggref *) n, &mul, &column) != NULL) || expression_tree_walker(n, factor_walker, cx);
}

bool
sift_agg_factor_constants(Query *q, bool apply)
{
	bool		changed = false;

	if (q->commandType != CMD_SELECT || !q->hasAggs)
		return false;
	if (!apply)
		return factor_walker((Node *) q->targetList, NULL) || factor_walker(q->havingQual, NULL);
	q->targetList = (List *) factor_mutator((Node *) q->targetList, &changed);
	q->havingQual = factor_mutator(q->havingQual, &changed);
	return changed;
}
