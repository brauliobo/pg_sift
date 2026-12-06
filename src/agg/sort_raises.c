/*
 * agg/sort_raises.c - whether a sort, grouping or window of a query may raise for its rows (agg/sort_raises.h): PostgreSQL compares their values by operators it resolves at run time
 * for a record, an array or a range (of a set operation too), and a frame offset of a window may be out of range; and whether a cast through text may.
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

/* a builtin scalar type (of a domain too), or a builtin range of one: not a user's, a record or an array, whose functions run those of its members */
static bool
builtin_scalar(Oid type)
{
	Oid			t = getBaseType(type);

	if (t < FirstNormalObjectId && get_typtype(t) == TYPTYPE_RANGE)
		t = get_range_subtype(t);
	return t < FirstNormalObjectId && get_typtype(t) == TYPTYPE_BASE && !type_is_array(t);
}

/* a comparison of values of the type by the sort and equality operators of sgc */
static bool
compare_raises(Oid type, const SortGroupClause *sgc)
{
	return !builtin_scalar(type) || sgc->sortop >= FirstNormalObjectId || sgc->eqop >= FirstNormalObjectId;
}

bool
agg_cast_raises(const CoerceViaIO *c)
{
	return c->resulttype != TEXTOID || !builtin_scalar(exprType((const Node *) c->arg));
}

bool
agg_sort_raises(List *clauses, List *tlist)
{
	foreach_node(SortGroupClause, sgc, clauses)
		if (compare_raises(exprType((Node *) get_sortgroupclause_expr(sgc, tlist)), sgc))
			return true;
	return false;
}

/* a UNION, INTERSECT or EXCEPT of the tree that drops duplicates or matches rows compares its columns by its groupClauses */
static bool
set_op_sorts_raise(const Node *n)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;
	ListCell   *t;
	ListCell   *c;

	if (n == NULL || IsA(n, RangeTblRef))
		return false;
	forboth(t, s->colTypes, c, s->groupClauses)
		if (compare_raises(lfirst_oid(t), lfirst_node(SortGroupClause, c)))
			return true;
	return set_op_sorts_raise(s->larg) || set_op_sorts_raise(s->rarg);
}

bool
agg_query_sorts_raise(const Query *q)
{
	foreach_node(WindowClause, wc, q->windowClause)
		if (frame_raises(wc) || agg_sort_raises(wc->partitionClause, q->targetList) || agg_sort_raises(wc->orderClause, q->targetList))
			return true;
	return agg_sort_raises(q->groupClause, q->targetList) || agg_sort_raises(q->distinctClause, q->targetList) || agg_sort_raises(q->sortClause, q->targetList) ||
		set_op_sorts_raise(q->setOperations);
}
