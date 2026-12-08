#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/plan/cte_read.h"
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

typedef struct ValuesRowSub
{
	const List *row;
	bool		ok;
} ValuesRowSub;

static Node *
subst_values_row(Node *n, ValuesRowSub *s)
{
	if (n == NULL || !s->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || v->varno != 1 || v->varattno < 1 || v->varattno > list_length(s->row))
		{
			s->ok = false;
			return NULL;
		}
		return copyObject((Node *) list_nth(s->row, v->varattno - 1));
	}
	return expression_tree_mutator(n, subst_values_row, s);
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
	if (outer_queries == NIL)
		return copy != NULL ? copy : q;
	foreach(lc, q->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);
		const Query *parent;
		const CommonTableExpr *cte = NULL;
		const Query *cq;
		const RangeTblEntry *vrte;
		List	   *vlists = NIL;
		bool		ok = true;

		if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup < 1 ||
			rte->ctelevelsup > (Index) list_length(outer_queries))
			continue;
		parent = list_nth_node(Query, outer_queries, rte->ctelevelsup - 1);
		foreach_node(CommonTableExpr, c, parent->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0)
				cte = c;
		if (cte == NULL || cte->cterecursive || !IsA(cte->ctequery, Query))
			continue;
		cq = (const Query *) cte->ctequery;
		if (cq->commandType != CMD_SELECT || cq->setOperations != NULL || cq->jointree == NULL ||
			list_length(cq->jointree->fromlist) != 1 || cq->jointree->quals != NULL ||
			list_length(cq->rtable) != 1 || cq->limitCount != NULL || cq->limitOffset != NULL ||
			cq->hasAggs || cq->hasWindowFuncs || cq->hasSubLinks)
			continue;
		vrte = linitial_node(RangeTblEntry, cq->rtable);
		if (vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL)
			continue;
		foreach_node(List, row, vrte->values_lists)
		{
			List	   *mrow = NIL;

			foreach_node(TargetEntry, te, cq->targetList)
			{
				ValuesRowSub s = {row, true};
				Node	   *sub;

				if (te->resjunk)
					continue;
				sub = subst_values_row((Node *) te->expr, &s);
				if (!s.ok || contain_volatile_functions(sub) ||
					agg_query_expr_may_raise(unconstify(Query *, cq), sub))
				{
					ok = false;
					break;
				}
				mrow = lappend(mrow, eval_const_expressions(NULL, sub));
			}
			if (!ok)
				break;
			vlists = lappend(vlists, mrow);
		}
		if (!ok)
			continue;
		if (copy == NULL)
			copy = copyObject(q);
		{
			const int	idx = foreach_current_index(lc);
			RangeTblEntry *nrte = copyObject(unconstify(RangeTblEntry *, vrte));

			nrte->values_lists = vlists;
			lfirst(list_nth_cell(copy->rtable, idx)) = nrte;
		}
	}
	return copy != NULL ? copy : q;
}
