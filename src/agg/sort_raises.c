/*
 * agg/sort_raises.c - whether a sort, grouping or window of a query may raise for its rows (agg/sort_raises.h): PostgreSQL compares their values by operators it resolves at run time
 * for a record, an array or a range (of a set operation too), and a frame offset of a window may be out of range; and whether a cast through text or an aggregate may.
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/call_raises.h"
#include "agg/int_bounds.h"
#include "agg/sort_raises.h"

/* a frame offset of a window that may raise: any but a constant ROWS or GROUPS count of 0 or more (a NULL, a negative count, a RANGE offset NaN or negative) */
bool
agg_window_frame_raises(int frameOptions, const Node *startOffset, const Node *endOffset)
{
	return (startOffset != NULL && ((frameOptions & FRAMEOPTION_RANGE) || !agg_int_const_in(unconstify(Node *, startOffset), 0, PG_INT64_MAX, false))) ||
		(endOffset != NULL && ((frameOptions & FRAMEOPTION_RANGE) || !agg_int_const_in(unconstify(Node *, endOffset), 0, PG_INT64_MAX, false)));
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
	if (c->resulttype == DATEOID && agg_iso_date_cast_bounds(c, NULL, NULL, NULL))
		return false;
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
		if (agg_window_frame_raises(wc->frameOptions, wc->startOffset, wc->endOffset) ||
			agg_sort_raises(wc->partitionClause, q->targetList) || agg_sort_raises(wc->orderClause, q->targetList))
			return true;
	return agg_sort_raises(q->groupClause, q->targetList) || agg_sort_raises(q->distinctClause, q->targetList) || agg_sort_raises(q->sortClause, q->targetList) ||
		set_op_sorts_raise(q->setOperations);
}

/*
 * an aggregate or window function that may raise for its input: any but a builtin count, bool_and, bool_or, every, ranking, integer sum or average (their sums are numeric or int8 of
 * int4 rows), and min or max of a type whose comparison raises for no value (not the arrays and records of a user's comparison)
 */
bool
agg_fn_raises(Oid fid)
{
	static const Oid safe[] = {F_COUNT_, F_COUNT_ANY, F_BOOL_AND, F_BOOL_OR, F_EVERY, F_ROW_NUMBER, F_RANK_, F_DENSE_RANK_, F_PERCENT_RANK_, F_CUME_DIST_,
		F_SUM_INT2, F_SUM_INT4, F_SUM_INT8, F_AVG_INT2, F_AVG_INT4, F_AVG_INT8,
		F_STDDEV_INT2, F_STDDEV_INT4, F_STDDEV_INT8, F_STDDEV_SAMP_INT2, F_STDDEV_SAMP_INT4, F_STDDEV_SAMP_INT8,
		F_STDDEV_POP_INT2, F_STDDEV_POP_INT4, F_STDDEV_POP_INT8,
		F_VARIANCE_INT2, F_VARIANCE_INT4, F_VARIANCE_INT8, F_VAR_SAMP_INT2, F_VAR_SAMP_INT4, F_VAR_SAMP_INT8,
		F_VAR_POP_INT2, F_VAR_POP_INT4, F_VAR_POP_INT8,
		F_ARRAY_AGG_ANYNONARRAY, F_STRING_AGG_TEXT_TEXT, F_STRING_AGG_BYTEA_BYTEA, F_MODE,
		F_MIN_INT2, F_MIN_INT4, F_MIN_INT8, F_MIN_OID, F_MIN_FLOAT4, F_MIN_FLOAT8, F_MIN_NUMERIC, F_MIN_DATE, F_MIN_TIME, F_MIN_TIMETZ, F_MIN_TIMESTAMP,
		F_MIN_TIMESTAMPTZ, F_MIN_INTERVAL, F_MIN_MONEY, F_MIN_TEXT, F_MIN_BPCHAR, F_MIN_TID, F_MIN_INET, F_MIN_PG_LSN, F_MIN_XID8,
		F_MAX_INT2, F_MAX_INT4, F_MAX_INT8, F_MAX_OID, F_MAX_FLOAT4, F_MAX_FLOAT8, F_MAX_NUMERIC, F_MAX_DATE, F_MAX_TIME, F_MAX_TIMETZ, F_MAX_TIMESTAMP,
		F_MAX_TIMESTAMPTZ, F_MAX_INTERVAL, F_MAX_MONEY, F_MAX_TEXT, F_MAX_BPCHAR, F_MAX_TID, F_MAX_INET, F_MAX_PG_LSN, F_MAX_XID8};

	for (int i = 0; i < lengthof(safe); i++)
		if (fid == safe[i])
			return false;
	return true;
}

static bool
float8_widened_input(const Node *arg)
{
	if (IsA(arg, FuncExpr))
	{
		const Oid	fn = ((const FuncExpr *) arg)->funcid;

		return fn == F_FLOAT8_INT2 || fn == F_FLOAT8_INT4 || fn == F_FLOAT8_INT8 || fn == F_FLOAT8_FLOAT4;
	}
	return false;
}

/* an aggregate that may raise for its rows: a numeric sum or average overflows but over a column of a bounded precision, which would take more rows than a table holds */
bool
agg_aggref_raises(const Aggref *a)
{
	const Node *arg = list_length(a->args) == 1 ? (Node *) linitial_node(TargetEntry, a->args)->expr : NULL;

	if ((a->aggkind != AGGKIND_NORMAL && a->aggdirectargs != NIL) || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	/* Widened inputs fit even after summing their squared deviations in float8. */
	if (a->aggfnoid == F_AVG_FLOAT4 ||
		((a->aggfnoid == F_AVG_FLOAT8 || a->aggfnoid == F_SUM_FLOAT8) && float8_widened_input(arg)))
		return false;
	if (a->aggfnoid == F_SUM_NUMERIC || a->aggfnoid == F_AVG_NUMERIC)
		return !IsA(arg, Var) || exprTypmod(arg) < (int32) VARHDRSZ;
	if ((a->aggfnoid == F_JSON_AGG
#ifdef F_JSON_AGG_STRICT
		 || a->aggfnoid == F_JSON_AGG_STRICT
#endif
		) && !a->aggvariadic && !a->aggstar && a->args != NIL)
	{
		const TargetEntry *te = linitial_node(TargetEntry, a->args);
		ListCell   *lc;
		bool		one = !te->resjunk;

		for_each_from(lc, a->args, 1)
			one = one && lfirst_node(TargetEntry, lc)->resjunk;
		return !one || !agg_json_value_type_safe(exprType((const Node *) te->expr), false);
	}
	return agg_fn_raises(a->aggfnoid);
}

bool
agg_aggref_trans_raises(const Aggref *a)
{
	return (a->aggfnoid != F_SUM_NUMERIC && a->aggfnoid != F_AVG_NUMERIC) ? agg_aggref_raises(a) :
		(a->aggkind != AGGKIND_NORMAL || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args));
}

bool
agg_winfunc_raises(const WindowFunc *w)
{
	if (w->winfnoid == F_LAG_ANYELEMENT || w->winfnoid == F_LAG_ANYELEMENT_INT4 ||
		w->winfnoid == F_LAG_ANYCOMPATIBLE_INT4_ANYCOMPATIBLE ||
		w->winfnoid == F_LEAD_ANYELEMENT || w->winfnoid == F_LEAD_ANYELEMENT_INT4 ||
		w->winfnoid == F_LEAD_ANYCOMPATIBLE_INT4_ANYCOMPATIBLE ||
		w->winfnoid == F_FIRST_VALUE || w->winfnoid == F_LAST_VALUE)
		return false;
	if ((w->winfnoid == F_JSON_AGG
#ifdef F_JSON_AGG_STRICT
		 || w->winfnoid == F_JSON_AGG_STRICT
#endif
		) && !w->winstar && list_length(w->args) == 1)
		return !agg_json_value_type_safe(exprType((const Node *) linitial(w->args)), false);
	return agg_fn_raises(w->winfnoid);
}
