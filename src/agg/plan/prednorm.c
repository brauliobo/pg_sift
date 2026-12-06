/*
 * agg/plan/prednorm.c - the comparison of one column a WHERE clause implies when the clause is no index qual itself: the leading column of a row comparison ((a, b) > (x, y) implies
 * a >= x), the column of a coalesce whose default fails the comparison (coalesce(a, k) < c is a < c when k < c is not true), the column of a nullif under a strict operator
 * (nullif(a, k) = c implies a = c), a IS NOT DISTINCT FROM of a constant that is not NULL (a = c) and the longest literal run r of a LIKE pattern (a LIKE '%x%r%' implies
 * a LIKE '%r%'). The scan prunes and filters by the implied comparison, and the clause still
 * decides every row it keeps. IS DISTINCT FROM a constant is also given as the tests of a clause of the scan (a <> c OR a IS NULL).
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "lib/stringinfo.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"

#include "agg/jsonpath.h"
#include "agg/plan/qual.h"
#include "col/am/preds.h"
#include "core/compat.h"

/* (a, b, ..) op (x, y, ..): the leading pair under the operator of its family that also holds on the ties of the leading column */
static Expr *
row_compare_lead(const RowCompareExpr *rc)
{
	const Node *l = linitial(rc->largs),
			   *r = linitial(rc->rargs);
	const int	kind = ROWCMP_KIND(rc),
				strat = kind == ROWCMP_LT || kind == ROWCMP_LE ? BTLessEqualStrategyNumber : kind == ROWCMP_GT || kind == ROWCMP_GE ? BTGreaterEqualStrategyNumber : InvalidStrategy;
	Oid			opno;

	if (strat == InvalidStrategy)
		return NULL;
	opno = get_opfamily_member(linitial_oid(rc->opfamilies), exprType(l), exprType(r), strat);
	return OidIsValid(opno) ? make_opclause(opno, BOOLOID, false, copyObject((Expr *) l), copyObject((Expr *) r), InvalidOid, linitial_oid(rc->inputcollids)) : NULL;
}

/* the value of op applied to the default of a coalesce and the other operand, both constants: what a row whose column is NULL compares as */
static bool
default_passes(PlannerInfo *root, OpExpr *op, Node *dflt, Node *other, bool dflt_left)
{
	OpExpr	   *test = copyObject(op);
	Node	   *v;

	test->args = dflt_left ? list_make2(dflt, other) : list_make2(other, dflt);
	v = eval_const_expressions(root, (Node *) test);
	return !IsA(v, Const) || (!((Const *) v)->constisnull && DatumGetBool(((Const *) v)->constvalue));
}

/* op with its operand at side replaced by n */
static Expr *
with_operand(OpExpr *op, int side, Node *n)
{
	OpExpr	   *q = copyObject(op);

	q->args = side == 0 ? list_make2(copyObject(n), lsecond(q->args)) : list_make2(linitial(q->args), copyObject(n));
	return (Expr *) q;
}

/* a column of a relation of the statement that no row holds NULL in, nor an outer join makes NULL */
static bool
never_null(PlannerInfo *root, const Var *v)
{
	const RelOptInfo *rel;

	if (v->varlevelsup != 0 || v->varattno <= 0 || v->varno >= root->simple_rel_array_size || (rel = root->simple_rel_array[v->varno]) == NULL)
		return false;
	return bms_is_empty(v->varnullingrels) && bms_is_member(v->varattno, rel->notnullattnums);
}

/* coalesce(a, k) op c, k and c constants: a op c when k op c is not true, so that a NULL column fails the clause as it fails a op c, or when a is never NULL */
static Expr *
coalesce_column(PlannerInfo *root, OpExpr *op, int side)
{
	const CoalesceExpr *ce = list_nth(op->args, side);
	Node	   *other = list_nth(op->args, 1 - side);
	const Node *col = list_length(ce->args) == 2 ? strip_relabel(linitial(ce->args)) : NULL;

	if (col == NULL || !IsA(col, Var) || !IsA(lsecond(ce->args), Const) || (!IsA(other, Const) && !IsA(other, Param)) ||
		(!never_null(root, (const Var *) col) && default_passes(root, op, lsecond(ce->args), other, side == 0)))
		return NULL;
	return with_operand(op, side, linitial(ce->args));
}

/* nullif(a, k) op c under a strict op: a row that passes has nullif(a, k) = a, so a op c */
static Expr *
nullif_column(OpExpr *op, int side)
{
	const NullIfExpr *ni = list_nth(op->args, side);

	return IsA(strip_relabel(linitial(ni->args)), Var) && op_strict(op->opno) ? with_operand(op, side, linitial(ni->args)) : NULL;
}

/* a LIKE pattern: '%r%' of its longest literal run r, its wildcards escaped, which every match holds */
static Expr *
like_run(const OpExpr *op)
{
	const Const *c = lsecond(op->args);
	const text *t;
	char	   *run;
	int			n;
	StringInfoData pat;

	if (op->opno != OID_TEXT_LIKE_OP || !IsA(c, Const) || c->constisnull)
		return NULL;
	t = DatumGetTextPP(c->constvalue);
	run = palloc(VARSIZE_ANY_EXHDR(t) + 1);
	if ((n = sift_like_longest_run(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), run)) < SIFT_LIKE_INFIX_MIN)
		return NULL;
	initStringInfo(&pat);
	appendStringInfoChar(&pat, '%');
	for (int i = 0; i < n; i++)
	{
		if (run[i] == '%' || run[i] == '_' || run[i] == '\\')
			appendStringInfoChar(&pat, '\\');
		appendStringInfoChar(&pat, run[i]);
	}
	appendStringInfoChar(&pat, '%');
	return make_opclause(op->opno, BOOLOID, false, copyObject((Expr *) linitial(op->args)),
						 (Expr *) makeConst(TEXTOID, -1, c->constcollid, -1, PointerGetDatum(cstring_to_text_with_len(pat.data, pat.len)), false, false), InvalidOid, op->inputcollid);
}

static Expr *
op_implied(PlannerInfo *root, OpExpr *op)
{
	if (list_length(op->args) != 2)
		return NULL;
	for (int side = 0; side < 2; side++)
	{
		const Node *n = list_nth(op->args, side);

		if (IsA(n, CoalesceExpr))
			return coalesce_column(root, op, side);
		if (IsA(n, NullIfExpr))
			return nullif_column(op, side);
	}
	return like_run(op);
}

/* NOT (a IS DISTINCT FROM c) with c not NULL: a = c */
static Expr *
not_distinct_equal(PlannerInfo *root, const BoolExpr *b)
{
	const DistinctExpr *d = linitial(b->args);
	Node	   *l,
			   *r;
	bool		flip;

	if (b->boolop != NOT_EXPR || !IsA(d, DistinctExpr))
		return NULL;
	l = linitial(d->args);
	r = lsecond(d->args);
	flip = IsA(strip_relabel(r), Var);
	if (flip && !OidIsValid(get_commutator(d->opno)))
		return NULL;
	if (flip)
	{
		Node	   *tmp = l;

		l = r;
		r = tmp;
	}
	if (!IsA(strip_relabel(l), Var))
		return NULL;
	if (IsA(r, Param))
		r = eval_const_expressions(root, r);
	if (!IsA(r, Const) || ((const Const *) r)->constisnull)
		return NULL;
	return make_opclause(flip ? get_commutator(d->opno) : d->opno, BOOLOID, false, copyObject((Expr *) l), copyObject((Expr *) r), InvalidOid, d->inputcollid);
}

static Expr *
implied_of(PlannerInfo *root, Expr *clause)
{
	switch (nodeTag(clause))
	{
		case T_RowCompareExpr:
			return row_compare_lead((const RowCompareExpr *) clause);
		case T_OpExpr:
			return op_implied(root, (OpExpr *) clause);
		case T_BoolExpr:
			return not_distinct_equal(root, (const BoolExpr *) clause);
		default:
			return NULL;
	}
}

Expr *
sift_agg_distinct_tests(const DistinctExpr *d)
{
	const bool	flip = IsA(linitial(d->args), Const);
	Expr	   *a = copyObject((Expr *) list_nth(d->args, flip));
	const Const *c = list_nth(d->args, !flip);
	NullTest   *nt = makeNode(NullTest);
	const Oid	ne = get_negator(flip ? get_commutator(d->opno) : d->opno);
	Expr	   *q;

	if (!IsA(c, Const) || IsA(a, Const) || (!c->constisnull && !OidIsValid(ne)))
		return NULL;
	nt->arg = a;
	nt->nulltesttype = c->constisnull ? IS_NOT_NULL : IS_NULL;
	nt->location = -1;
	if (c->constisnull)
		return (Expr *) nt;
	q = make_orclause(list_make2(make_opclause(ne, BOOLOID, false, copyObject(a), copyObject((Expr *) c), InvalidOid, d->inputcollid), nt));
	fix_opfuncids((Node *) q);
	return q;
}

Expr *
sift_agg_implied_qual(PlannerInfo *root, Expr *clause)
{
	Expr	   *q = implied_of(root, clause);

	if (q != NULL)
		fix_opfuncids((Node *) q);
	return q;
}
