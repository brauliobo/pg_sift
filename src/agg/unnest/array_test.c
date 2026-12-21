/*
 * agg/unnest/array_test.c - arr @> constant (constant <@ arr), arr && constant and constant = ANY (arr) over an array column whose elements the index keeps (paths 'arr[] text', 'arr[] int4'),
 * as a test of the elements of the scan of an unnest (agg/unnest/path.h): each element of a containment's constant is a part, an overlap or ANY is one part some element equals. A part is a
 * list of clauses, each a list of the predicates it is the OR of (sift_agg_unnest_path_quals).
 */
/* check-memory: allow-allocs every list here follows the text of one statement, not the rows of the table */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/kern/kern.h"
#include "agg/jsonpath.h"
#include "agg/unnest/path.h"

/* the elements of a row of an array whose column has no statistics of them */
#define ARRAY_DEFAULT_ELEMS		10

/* an element type whose equality the leaves of the elements decide by the stored value */
static bool
elem_type_ok(Oid type)
{
	return type == TEXTOID || type == INT2OID || type == INT4OID || type == INT8OID;
}

/* the constant and the array side of the call, and whether it is ANY of a scalar (else a containment or an overlap of an array constant); false: no such call */
static bool
call_sides(const Node *e, const Const **c, const Expr **array, bool *scalar)
{
	const List *args = IsA(e, OpExpr) ? ((const OpExpr *) e)->args : IsA(e, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) e)->args : NIL;
	const Node *l = list_length(args) == 2 ? sift_strip_relabel(linitial(args)) : NULL;
	const Node *r = l != NULL ? sift_strip_relabel(lsecond(args)) : NULL;
	Oid			opno;
	bool		left;

	if (l == NULL)
		return false;
	*scalar = IsA(e, ScalarArrayOpExpr);
	opno = *scalar ? ((const ScalarArrayOpExpr *) e)->opno : ((const OpExpr *) e)->opno;
	if (*scalar)
	{
		*c = (const Const *) l;
		*array = (const Expr *) r;
		return ((const ScalarArrayOpExpr *) e)->useOr && IsA(l, Const) && !IsA(r, Const) && opno < FirstNormalObjectId && op_mergejoinable(opno, (*c)->consttype);
	}
	if (opno != OID_ARRAY_CONTAINS_OP && opno != OID_ARRAY_CONTAINED_OP && opno != OID_ARRAY_OVERLAP_OP)
		return false;
	left = opno == OID_ARRAY_CONTAINED_OP || (opno == OID_ARRAY_OVERLAP_OP && IsA(l, Const));
	*c = (const Const *) (left ? l : r);
	*array = (const Expr *) (left ? r : l);
	return IsA(*c, Const) && !IsA(*array, Const);
}

/* the operator tests the elements of the array side by their stored values: a deterministic collation for text */
static bool
collation_ok(const Node *e)
{
	const Oid	coll = exprInputCollation(e);

	return !OidIsValid(coll) || get_collation_isdeterministic(coll);
}

/* the values of the constant (one for ANY), NIL for NULL, an empty or multi-dimensional array, a NULL element or more than SIFT_AGG_XPARTS values */
static List *
const_values(const Const *c, bool scalar, Oid elem)
{
	ArrayType  *a;
	Datum	   *el;
	bool	   *nl;
	int			n;
	int16		len;
	bool		byval;
	char		align;
	List	   *out = NIL;

	if (c->constisnull)
		return NIL;
	if (scalar)
		return c->consttype == elem ? list_make1((void *) c) : NIL;
	a = DatumGetArrayTypeP(c->constvalue);
	if (ARR_NDIM(a) != 1 || ARR_ELEMTYPE(a) != elem)
		return NIL;
	get_typlenbyvalalign(elem, &len, &byval, &align);
	deconstruct_array(a, elem, len, byval, align, &el, &nl, &n);
	if (n == 0 || n > SIFT_AGG_XPARTS)
		return NIL;
	for (int i = 0; i < n; i++)
	{
		if (nl[i])
			return NIL;
		out = lappend(out, makeConst(elem, -1, InvalidOid, len, el[i], false, byval));
	}
	return out;
}

static List *
call_values(const Node *e, const Expr **array)
{
	const Expr *arr;
	const Const *c;
	bool		scalar;
	Oid			elem;

	if (!call_sides(e, &c, &arr, &scalar) || !elem_type_ok(elem = get_element_type(exprType((const Node *) arr))) || !collation_ok(e))
		return NIL;
	if (array != NULL)
		*array = arr;
	return const_values(c, scalar, elem);
}

bool
sift_agg_array_test_call(const Node *e)
{
	return call_values(e, NULL) != NIL;
}

const Expr *
sift_agg_array_test_array(const Node *e)
{
	const Expr *array = NULL;

	return call_values(e, &array) != NIL ? array : NULL;
}

/* @> (<@ commuted): every value is an element; && and ANY: some element is one of them */
static bool
every_value(const Node *e)
{
	return IsA(e, OpExpr) && ((const OpExpr *) e)->opno != OID_ARRAY_OVERLAP_OP;
}

List *
sift_agg_array_test_parts(const Node *e)
{
	List	   *preds = NIL,
			   *parts = NIL;

	foreach_node(Const, v, call_values(e, NULL))
		preds = lappend(preds, sift_agg_unnest_cmp_pred(0, v->consttype, SCMP_EQ, v->constvalue));
	if (!every_value(e))
		return preds == NIL ? NIL : list_make1(list_make1(preds));
	foreach_ptr(Expr, pred, preds)
		parts = lappend(parts, list_make1(list_make1(pred)));
	return parts;
}

double
sift_agg_array_test_ops(PlannerInfo *root, const Node *e)
{
	VariableStatData vd;
	AttStatsSlot sl;
	double		n = ARRAY_DEFAULT_ELEMS;

	examine_variable(root, (Node *) sift_agg_array_test_array(e), 0, &vd);
	if (HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_DECHIST, InvalidOid, ATTSTATSSLOT_NUMBERS))
	{
		if (sl.nnumbers > 0)
			n = sl.numbers[sl.nnumbers - 1];
		free_attstatsslot(&sl);
	}
	ReleaseVariableStats(vd);
	return 1 + n * list_length(call_values(e, NULL));
}
