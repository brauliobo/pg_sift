/*
 * core/store/table_qual.c - the quals of a sift_table its store decides as they are written (core/store/table_qual.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/stratnum.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "col/am.h"
#include "core/store/table_qual.h"
#include "core/float4.h"

/* The types of a constant a sift_table's store compares an integer-like column with, whatever the width of the column (the other types are compared with a column of their own type) */
static bool
table_const_type(Oid typid)
{
	switch (typid)
	{
		case BOOLOID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return true;
		default:
			return false;
	}
}

/* The types of a constant the store turns into a value of a predicate (col/am/preds.c): the integer-like and time types, the floats and numeric */
static bool
table_key_type(Oid typid)
{
	return table_const_type(typid) || typid == FLOAT4OID || typid == FLOAT8OID || typid == NUMERICOID;
}

static bool
table_holds(const SiftStoreSchema *t, AttrNumber attno)
{
	return attno > 0 && attno <= t->natts && t->att_first[attno] >= 0;
}

bool
sift_store_table_col_exact(const SiftStoreSchema *t, AttrNumber attno)
{
	const SiftColDef *d;

	if (!table_holds(t, attno))
		return false;
	d = &t->leaves->cols[t->att_first[attno]];
	return !(d->flags & SIFT_COLD_LOSSY) && !sift_col_def_is_wide(d) && d->store != SIFT_COLS_STR && d->type != SIFT_COLT_VARLENA && d->type != SIFT_COLT_TIMETZ && d->type != SIFT_COLT_OTHER;
}

/* Of the time types a date or the column's own type: a timestamptz on a timestamp has no exact bound, and the others none past the range */
static bool
table_time_exact(Oid coltype, Oid typid)
{
	return typid == coltype || typid == DATEOID || (coltype == DATEOID && typid == TIMESTAMPOID);
}

/*
 * Does the store test the constant exactly against a column of type coltype (col/am/preds.c gives the others up to the heap, as IS NOT NULL)? Not a NaN, not a numeric the leaf cannot
 * hold or, for =, of more digits than its scale, and a time as table_time_exact says
 */
static bool
table_value_exact(Oid coltype, int scale, Oid typid, Datum value, bool eq)
{
	switch (typid)
	{
		case FLOAT4OID:
			return !isnan(sift_f4_datum_wide(value));
		case FLOAT8OID:
			return !isnan(DatumGetFloat8(value));
		case NUMERICOID:
			return sift_col_numeric_key_fits(scale, value) &&
				(!eq || sift_col_numeric_key(scale, value, SIFT_COL_ROUND_DOWN) == sift_col_numeric_key(scale, value, SIFT_COL_ROUND_UP));
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return table_time_exact(coltype, typid);
		default:
			return true;
	}
}

bool
sift_store_table_operand_exact(Oid coltype, int scale, const Node *operand, bool eq)
{
	const Oid	typid = exprType(operand);

	if (IsA(operand, Const) && ((const Const *) operand)->constisnull)
		return true;
	if (IsA(operand, Const))
		return table_value_exact(coltype, scale, typid, ((const Const *) operand)->constvalue, eq);
	switch (typid)
	{
		case FLOAT4OID:
		case FLOAT8OID:
		case NUMERICOID:
			return false;
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return table_time_exact(coltype, typid);
		default:
			return true;
	}
}

static int
table_scale(const SiftStoreSchema *t, AttrNumber attno)
{
	return t->leaves->cols[t->att_first[attno]].scale;
}

/* The attribute of the table a Var of the query's own level is whose comparisons the store decides, 0 for any other expression */
static AttrNumber
table_column(const SiftStoreSchema *t, Node *e)
{
	e = sift_strip_relabel(e);
	if (e == NULL || !IsA(e, Var) || ((Var *) e)->varlevelsup != 0 || !sift_store_table_col_exact(t, ((Var *) e)->varattno))
		return 0;
	return ((Var *) e)->varattno;
}

static Expr *
table_compare(const SiftStoreSchema *t, OpExpr *op)
{
	OpExpr	   *q = copyObject(op);
	Node	   *l = linitial(q->args),
			   *r = lsecond(q->args);
	AttrNumber	att;
	int			strat;

	if (list_length(q->args) != 2)
		return NULL;
	if (!sift_store_commute_opexpr(q, &l, &r))
		return NULL;
	att = table_column(t, l);
	if (att == 0 || !IsA(r, Const) || ((Const *) r)->constisnull || !table_key_type(((Const *) r)->consttype) ||
		!(((Const *) r)->consttype == exprType(l) || (table_const_type(((Const *) r)->consttype) && table_const_type(exprType(l)))))
		return NULL;
	strat = get_op_opfamily_strategy(q->opno, t->att_opfamily[att]);
	if (strat < BTLessStrategyNumber || strat > BTGreaterStrategyNumber ||
		!sift_store_table_operand_exact(exprType(l), table_scale(t, att), r, strat == BTEqualStrategyNumber))
		return NULL;
	linitial(q->args) = sift_strip_relabel(l);
	return (Expr *) q;
}

bool
sift_store_commute_opexpr(OpExpr *q, Node **lp, Node **rp)
{
	if (IsA(*rp, Var) && IsA(*lp, Const))
	{
		q->opno = get_commutator(q->opno);
		if (!OidIsValid(q->opno))
			return false;
		q->opfuncid = get_opcode(q->opno);
		q->args = list_make2(*rp, *lp);
		*lp = *rp;
		*rp = lsecond(q->args);
	}
	return true;
}

void
sift_store_deconstruct_array(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n)
{
	int16		len;
	bool		byval;
	char		align;

	get_typlenbyvalalign(elemtype, &len, &byval, &align);
	deconstruct_array(arr, elemtype, len, byval, align, el, nl, n);
}

static bool
table_array_exact(const SiftStoreSchema *t, AttrNumber attno, Oid typid, ArrayType *arr)
{
	Datum	   *el;
	bool	   *nl;
	int			n;

	sift_store_deconstruct_array(arr, typid, &el, &nl, &n);
	for (int i = 0; i < n; i++)
		if (!nl[i] && !table_value_exact(typid, table_scale(t, attno), typid, el[i], true))
			return false;
	return true;
}

/* An IN list of constants on a column of a sift_table: the store takes it as one array key of equalities */
static Expr *
table_in_list(const SiftStoreSchema *t, ScalarArrayOpExpr *sa)
{
	Node	   *l = linitial(sa->args),
			   *r = lsecond(sa->args);
	AttrNumber	att = table_column(t, l);

	if (!sa->useOr || att == 0 || !IsA(r, Const) || ((Const *) r)->constisnull || !table_key_type(exprType(l)) ||
		get_element_type(((Const *) r)->consttype) != exprType(l) ||
		get_op_opfamily_strategy(sa->opno, t->att_opfamily[att]) != BTEqualStrategyNumber ||
		!table_array_exact(t, att, exprType(l), DatumGetArrayTypeP(((Const *) r)->constvalue)))
		return NULL;
	sa = copyObject(sa);
	linitial(sa->args) = sift_strip_relabel(l);
	return (Expr *) sa;
}

static Expr *
table_null_test(const SiftStoreSchema *t, NullTest *nt)
{
	if (nt->argisrow || table_column(t, (Node *) nt->arg) == 0)
		return NULL;
	nt = copyObject(nt);
	nt->arg = (Expr *) sift_strip_relabel((Node *) nt->arg);
	return (Expr *) nt;
}

OpExpr *
sift_store_bool_qual(Expr *clause)
{
	const bool	neg = is_notclause(clause);
	Node	   *arg = sift_strip_relabel(neg ? linitial(((BoolExpr *) clause)->args) : (Node *) clause);

	return IsA(arg, Var) && exprType(arg) == BOOLOID ?
		(OpExpr *) make_opclause(BooleanEqualOperator, BOOLOID, false, (Expr *) arg, (Expr *) makeBoolConst(!neg, false), InvalidOid, InvalidOid) : NULL;
}

Expr *
sift_store_table_qual(const SiftStoreSchema *t, Expr *clause)
{
	switch (nodeTag(clause))
	{
		case T_Var:
		case T_BoolExpr:
			{
				OpExpr	   *op = sift_store_bool_qual(clause);

				return op == NULL ? NULL : table_compare(t, op);
			}
		case T_OpExpr:
			return table_compare(t, (OpExpr *) clause);
		case T_ScalarArrayOpExpr:
			return table_in_list(t, (ScalarArrayOpExpr *) clause);
		case T_NullTest:
			return table_null_test(t, (NullTest *) clause);
		default:
			return NULL;
	}
}
