#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"

#include "agg/plan/cte_read_int.h"

typedef struct ProjectionWalk
{
	const Query *top;
	const Query *owner;
	const CommonTableExpr *cte;
	List	   *stack;
} ProjectionWalk;

static bool
function_inputs_are_columns(const RangeTblEntry *fn, const ProjectionWalk *w)
{
	const Query *q = linitial_node(Query, w->stack);
	List	   *vars = pull_var_clause((Node *) fn->functions, PVC_RECURSE_PLACEHOLDERS);
	bool		ok = true;

	foreach_node(Var, v, vars)
	{
		const RangeTblEntry *rte = rt_fetch(v->varno, q->rtable);
		const TargetEntry *te;

		if (v->varlevelsup != 0 || v->varattno <= 0 ||
			(rte->rtekind != RTE_RELATION &&
			 !(rte->rtekind == RTE_CTE && !rte->self_reference &&
			   rte->ctelevelsup < (Index) list_length(w->stack) && list_nth(w->stack, rte->ctelevelsup) == w->owner &&
			   strcmp(rte->ctename, w->cte->ctename) == 0 &&
			   (te = get_tle_by_resno(castNode(Query, w->cte->ctequery)->targetList, v->varattno)) != NULL && IsA(te->expr, Var))))
		{ ok = false; break; }
	}
	list_free(vars);
	return ok;
}

static bool
can_push_qual(Node *n, ProjectionWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);
		bool		push;

		if (n == w->cte->ctequery)
			return false;
		if (q->havingQual != NULL || q->hasSubLinks || (q->hasAggs && q->groupClause == NIL))
			return true;
		w->stack = lcons(q, w->stack);
		push = query_tree_walker(q, can_push_qual, w, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		w->stack = list_delete_first(w->stack);
		return push;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, n);

		return rte->securityQuals != NIL || rte->tablesample != NULL ||
			(rte->lateral && (rte->rtekind != RTE_FUNCTION || !function_inputs_are_columns(rte, w)));
	}
	if (IsA(n, FromExpr) && castNode(FromExpr, n)->quals != NULL)
		return true;
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = castNode(JoinExpr, n);
		const FromExpr *from = w->top->jointree;

		if (j->quals != NULL && !(IsA(j->quals, Const) && !castNode(Const, j->quals)->constisnull &&
								 DatumGetBool(castNode(Const, j->quals)->constvalue)) &&
			!(list_length(from->fromlist) == 1 && linitial(from->fromlist) == j && sift_cte_spine_keeps_quals_above(w->top, j)))
			return true;
	}
	return expression_tree_walker(n, can_push_qual, w);
}

/* The join bounds apply to projected values as long as no reader can turn them into an input predicate. */
bool
sift_cte_projects_after_join(Query *top, const Query *owner, const CommonTableExpr *cte)
{
	const Query *body = castNode(Query, cte->ctequery);
	const FromExpr *from = body->jointree;
	const JoinExpr *j;
	ProjectionWalk w = {.top = top, .owner = owner, .cte = cte};

	if (body->hasAggs || body->hasSubLinks || body->hasTargetSRFs || body->hasWindowFuncs || body->groupClause != NIL ||
		body->havingQual != NULL || from == NULL || from->quals != NULL || list_length(from->fromlist) != 1 ||
		!IsA(linitial(from->fromlist), JoinExpr))
		return false;
	j = linitial_node(JoinExpr, from->fromlist);
	return j->jointype == JOIN_INNER && j->quals != NULL && IsA(j->larg, RangeTblRef) && IsA(j->rarg, RangeTblRef) &&
		!can_push_qual((Node *) top, &w);
}
