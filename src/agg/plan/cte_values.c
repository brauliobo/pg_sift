#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

static void
collect_inner_join_quals(const Node *n, List **quals)
{
	if (n == NULL)
		return;
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		foreach_ptr(Node, item, fe->fromlist)
			collect_inner_join_quals(item, quals);
		if (fe->quals != NULL)
			*quals = list_concat(*quals, make_ands_implicit((Expr *) fe->quals));
	}
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *je = (const JoinExpr *) n;

		if (je->jointype == JOIN_INNER)
		{
			collect_inner_join_quals(je->larg, quals);
			collect_inner_join_quals(je->rarg, quals);
			if (je->quals != NULL)
				*quals = list_concat(*quals, make_ands_implicit((Expr *) je->quals));
		}
		else if (je->jointype == JOIN_LEFT)
			collect_inner_join_quals(je->larg, quals);
		else if (je->jointype == JOIN_RIGHT)
			collect_inner_join_quals(je->rarg, quals);
	}
}

Query *
sift_cte_resolve_values_rtes(Query *q, const List *outer_queries)
{
	Query	   *copy = NULL;
	List	   *jquals = NIL;
	ListCell   *lc;

	if (q == NULL)
		return q;
	if (q->jointree != NULL)
	{
		bool		has_join = false;

		foreach_ptr(Node, item, q->jointree->fromlist)
			if (IsA(item, JoinExpr))
				has_join = true;
		if (has_join)
		{
			collect_inner_join_quals((const Node *) q->jointree, &jquals);
			if (jquals != NIL)
			{
				copy = copyObject(q);
				copy->jointree->quals = (Node *) make_ands_explicit(jquals);
			}
		}
	}
	foreach(lc, q->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);
		List	   *vlists = NIL;

		if (!((rte->rtekind == RTE_CTE && !rte->self_reference) ||
			  (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)) ||
			!sift_cte_resolve_rte_values_rows(q, rte, outer_queries, 0, &vlists))
			continue;
		if (copy == NULL)
			copy = copyObject(q);
		{
			const int	idx = foreach_current_index(lc);
			RangeTblEntry *nrte = copyObject(unconstify(RangeTblEntry *, rte));

			nrte->rtekind = RTE_VALUES;
			nrte->values_lists = vlists;
			nrte->subquery = NULL;
			nrte->ctename = NULL;
			nrte->ctelevelsup = 0;
			nrte->self_reference = false;
			nrte->coltypes = NIL;
			nrte->coltypmods = NIL;
			nrte->colcollations = NIL;
			lfirst(list_nth_cell(copy->rtable, idx)) = nrte;
		}
	}
	return copy != NULL ? copy : q;
}
