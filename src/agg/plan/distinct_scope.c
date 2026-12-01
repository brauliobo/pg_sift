/*
 * agg/plan/distinct_scope.c - SELECT DISTINCT semi-scope recognition (agg/plan/distinct_scope.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/plan/distinct_scope.h"
#include "col/am.h"
#include "core/catalog.h"

static bool
scannable_rel(Oid relid)
{
	Relation	rel;
	bool		found = false;

	if (sift_relid_is_sift_table(relid))
		return true;
	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		return false;
	if (rel->rd_rel->relhasindex)
		foreach_oid(ix, RelationGetIndexList(rel))
			found |= sift_relid_relam(ix) == sift_catalog()->col_am;
	RelationClose(rel);
	return found;
}

static bool
has_scannable_rte(const Query *q)
{
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_RELATION && scannable_rel(rte->relid))
			return true;
	return false;
}

static bool
has_join_or_sublink(const Query *q)
{
	return q->hasSubLinks ||
		(q->jointree != NULL &&
		 (list_length(q->jointree->fromlist) > 1 ||
		  (list_length(q->jointree->fromlist) == 1 && IsA(linitial(q->jointree->fromlist), JoinExpr))));
}

static bool
distinct_to_group_ok(Query *q)
{
	return q->commandType == CMD_SELECT &&
		q->distinctClause != NIL && !q->hasDistinctOn &&
		!q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL &&
		!q->hasWindowFuncs && !q->hasTargetSRFs && q->setOperations == NULL && q->rowMarks == NIL &&
		!contain_volatile_functions((Node *) q->targetList) &&
		has_scannable_rte(q) && has_join_or_sublink(q);
}

typedef struct DistinctWalk
{
	bool		apply;
	bool		found;
	int			in_sublink;
} DistinctWalk;

static bool
walk_distinct(Node *n, DistinctWalk *w)
{
	Query	   *q;

	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;
		bool		r;

		/* Do not convert SELECT DISTINCT inside ANY/EXISTS sublinks into GROUP BY, which blocks semi-join pull-up. */
		w->in_sublink += (sl->subLinkType == ANY_SUBLINK || sl->subLinkType == EXISTS_SUBLINK);
		r = expression_tree_walker(n, walk_distinct, w);
		w->in_sublink -= (sl->subLinkType == ANY_SUBLINK || sl->subLinkType == EXISTS_SUBLINK);
		return r;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, walk_distinct, w);
	q = (Query *) n;
	if (w->in_sublink == 0 && distinct_to_group_ok(q))
	{
		w->found = true;
		if (!w->apply)
			return true;
		q->groupClause = copyObject(q->distinctClause);
		q->distinctClause = NIL;
		q->hasAggs = true;
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		int			saved = w->in_sublink;

		w->in_sublink = 0;
		if (walk_distinct(cte->ctequery, w) && !w->apply)
		{
			w->in_sublink = saved;
			return true;
		}
		w->in_sublink = saved;
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier)
		{
			int			saved = w->in_sublink;

			w->in_sublink = 0;
			if (walk_distinct((Node *) rte->subquery, w) && !w->apply)
			{
				w->in_sublink = saved;
				return true;
			}
			w->in_sublink = saved;
		}
	}
	return query_tree_walker(q, walk_distinct, w, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
}

bool
sift_agg_distinct_semi_scope(Query *q, bool apply)
{
	DistinctWalk w = {.apply = apply};

	if (q == NULL || q->commandType != CMD_SELECT)
		return false;
	walk_distinct((Node *) q, &w);
	return w.found;
}
