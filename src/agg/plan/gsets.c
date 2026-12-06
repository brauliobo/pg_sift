/*
 * agg/plan/gsets.c - GROUP BY GROUPING SETS ((a, b)) of one non-empty set groups as GROUP BY a, b does: the statement is planned as the plain GROUP BY, which the aggregate scans
 * take. A statement that asks GROUPING() keeps its grouping sets.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_agg.h"

#include "agg/agg.h"
#include "agg/plan/flat_rewrite.h"

static bool
grouping_func_walker(Node *n, int *depth)
{
	bool		found;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, GroupingFunc))
		return ((GroupingFunc *) n)->agglevelsup == (Index) *depth;
	if (!IsA(n, Query))
		return expression_tree_walker(n, grouping_func_walker, depth);
	(*depth)++;
	found = query_tree_walker((Query *) n, grouping_func_walker, depth, 0);
	(*depth)--;
	return found;
}

static bool
asks_grouping(Query *q)
{
	int			depth = 0;

	return query_tree_walker(q, grouping_func_walker, &depth, 0);
}

static bool
one_set_is_group_by(Query *q)
{
	List	   *sets = expand_grouping_sets(q->groupingSets, q->groupDistinct, 2);
	List	   *refs = NIL;

	if (list_length(sets) != 1 || linitial(sets) == NIL)
		return false;
	foreach_node(SortGroupClause, sgc, q->groupClause)
		refs = list_append_unique_int(refs, (int) sgc->tleSortGroupRef);
	foreach_int(ref, (List *) linitial(sets))
		if (!list_member_int(refs, ref))
			return false;
	foreach_int(ref, refs)
		if (!list_member_int(linitial(sets), ref))
			return false;
	return true;
}

static bool
plain_level(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		if (q->groupingSets != NIL && one_set_is_group_by(q) && !asks_grouping(q))
		{
			q->groupingSets = NIL;
			q->groupDistinct = false;
		}
		return query_tree_walker(q, plain_level, cx, 0);
	}
	return expression_tree_walker(n, plain_level, cx);
}

void
sift_agg_plain_grouping_sets(Query *q)
{
	plain_level((Node *) q, NULL);
}
