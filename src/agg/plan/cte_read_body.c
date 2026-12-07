#include "postgres.h"

#include "nodes/makefuncs.h"

#include "agg/jsonb_check.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

/* an aggregate of the body whose inputs raise nothing: it raises only while it folds the rows of a group */
static bool
folds_safe_inputs(Query *body, Expr *e)
{
	const Aggref *a = (const Aggref *) e;

	return IsA(e, Aggref) && a->agglevelsup == 0 && !agg_query_expr_may_raise(body, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter));
}

bool
sift_cte_check_body(Query *top, const Query *owner, const CommonTableExpr *cte, const List *ancestors,
					const List *parents_top_first, const List *safe_queries, bool force_where_raises, CteBodyRaises *out)
{
	Query	   *body = castNode(Query, cte->ctequery);
	Query	   *chk_body = copyObject(sift_cte_resolve_values_rtes(body, ancestors));
	Query		rest;
	bool		projection_quals;

	sift_agg_strip_checked_jsonb_srfs(chk_body, ancestors, owner, body, cte->ctename);
	rest = *(Query *) copyObject(chk_body);
	/* Caller checked !read->raises_below: every outer CTE referenced inside body was already proven quiet. */
	sift_cte_strip_sublinks((Node *) &rest, false);
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL;
	rest.havingQual = NULL;
	if (rest.jointree != NULL)
		rest.jointree = makeFromExpr(chk_body->jointree->fromlist, NULL);
	out->rest = agg_query_sorts_raise(chk_body) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) &rest, safe_queries, false) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->havingQual, safe_queries, true);
	out->where = force_where_raises || (chk_body->jointree != NULL && chk_body->jointree->quals != NULL &&
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->jointree->quals, safe_queries, false));
	if (out->where && (chk_body->hasAggs || chk_body->groupClause != NIL || chk_body->groupingSets != NIL || chk_body->havingQual != NULL ||
		chk_body->limitCount != NULL || chk_body->limitOffset != NULL || chk_body->setOperations != NULL || chk_body->hasWindowFuncs || chk_body->distinctClause != NIL))
		return false;
	projection_quals = !out->where && !out->rest;

	foreach_node(TargetEntry, te, chk_body->targetList)
	{
		if (!agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, IsA(te->expr, Aggref)) ||
			(projection_quals && !agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, true) &&
			 sift_cte_projects_after_join(top, owner, cte, te->resno)))
			continue;
		if (te->resjunk)
			return false;
		out->raising = bms_add_member(out->raising, te->resno);
		if (folds_safe_inputs(chk_body, te->expr))
			out->folded = bms_add_member(out->folded, te->resno);
	}
	out->only_hoist_where = out->raising == NULL && out->where && !out->rest &&
		sift_cte_body_only_hoist_where_raises(parents_top_first, ancestors, cte, safe_queries);
	return true;
}
