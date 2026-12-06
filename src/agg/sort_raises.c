/*
 * agg/sort_raises.c - whether a sort, grouping or window of a query may raise for its rows (agg/sort_raises.h): PostgreSQL compares their values by operators it resolves at run time
 * for a record, an array or a range, and a frame offset of a window may be out of range.
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "agg/int_bounds.h"
#include "agg/sort_raises.h"

/* a frame offset of a window that may raise: any but a constant ROWS or GROUPS count of 0 or more (a NULL, a negative count, a RANGE offset NaN or negative) */
static bool
frame_raises(const WindowClause *wc)
{
	return (wc->startOffset != NULL && ((wc->frameOptions & FRAMEOPTION_RANGE) || !agg_int_const_in(wc->startOffset, 0, PG_INT64_MAX, false))) ||
		(wc->endOffset != NULL && ((wc->frameOptions & FRAMEOPTION_RANGE) || !agg_int_const_in(wc->endOffset, 0, PG_INT64_MAX, false)));
}

bool
agg_sort_raises(List *clauses, List *tlist)
{
	foreach_node(SortGroupClause, sgc, clauses)
	{
		Oid			t = getBaseType(exprType((Node *) get_sortgroupclause_expr(sgc, tlist)));

		if (t >= FirstNormalObjectId || get_typtype(t) != TYPTYPE_BASE || type_is_array(t) || sgc->sortop >= FirstNormalObjectId || sgc->eqop >= FirstNormalObjectId)
			return true;
	}
	return false;
}

bool
agg_query_sorts_raise(const Query *q)
{
	foreach_node(WindowClause, wc, q->windowClause)
		if (frame_raises(wc) || agg_sort_raises(wc->partitionClause, q->targetList) || agg_sort_raises(wc->orderClause, q->targetList))
			return true;
	return agg_sort_raises(q->groupClause, q->targetList) || agg_sort_raises(q->distinctClause, q->targetList) || agg_sort_raises(q->sortClause, q->targetList);
}
