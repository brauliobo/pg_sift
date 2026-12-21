/*
 * agg/plan/prednorm.c - the comparison of one column a WHERE clause implies when the clause is no index qual itself: the leading column of a row comparison ((a, b) > (x, y) implies
 * a >= x), the column of a coalesce whose default fails the comparison (coalesce(a, k) < c is a < c when k < c is not true), the column of a nullif under a strict operator
 * (nullif(a, k) = c implies a = c), a IS NOT DISTINCT FROM of a constant that is not NULL (a = c) and the longest literal run r of a LIKE pattern (a LIKE '%x%r%' implies
 * a LIKE '%r%'). The scan prunes and filters by the implied comparison, and the clause still
 * decides every row it keeps. IS DISTINCT FROM a constant is also given as the tests of a clause of the scan (a <> c OR a IS NULL).
 */
/* check-memory: allow-allocs every array here follows the clauses of one statement, not the rows of the table */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/jsonpath.h"
#include "agg/plan/flat_rewrite.h"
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
	const Node *col = list_length(ce->args) == 2 ? sift_strip_relabel(linitial(ce->args)) : NULL;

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

	return IsA(sift_strip_relabel(linitial(ni->args)), Var) && op_strict(op->opno) ? with_operand(op, side, linitial(ni->args)) : NULL;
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
	flip = IsA(sift_strip_relabel(r), Var);
	if (flip && !OidIsValid(get_commutator(d->opno)))
		return NULL;
	if (flip)
	{
		Node	   *tmp = l;

		l = r;
		r = tmp;
	}
	if (!IsA(sift_strip_relabel(l), Var))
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

/* ---- Pre-copy / pre-costing homogeneous OR equality normalization ---- */

typedef struct OrEqTerm
{
	Expr	   *key;
	const Const *val;
	Oid			opno;
	Oid			inputcollid;
	Oid			arrtype;
} OrEqTerm;

static Node *normalize_or_node(Node *n);
static void normalize_or_query(Query *q);

/* Safe same-key constant equality candidate: strict immutable built-in equality on a plain (or relabeled) Var. Returns resolved opno or InvalidOid. */
static Oid
extract_or_eq(const Node *n, OrEqTerm *out)
{
	const OpExpr *op;
	Node	   *l,
			   *r,
			   *key;
	const Const *val;
	Oid			opno,
				opfuncid,
				arrtype;

	if (!IsA(n, OpExpr))
		return InvalidOid;
	op = (const OpExpr *) n;
	if (op->opresulttype != BOOLOID || op->opretset || list_length(op->args) != 2)
		return InvalidOid;
	l = linitial(op->args);
	r = lsecond(op->args);
	if (IsA(r, Const) && !IsA(l, Const))
	{
		key = l;
		val = (const Const *) r;
		opno = op->opno;
	}
	else if (IsA(l, Const) && !IsA(r, Const))
	{
		opno = get_commutator(op->opno);
		if (!OidIsValid(opno))
			return InvalidOid;
		key = r;
		val = (const Const *) l;
	}
	else
		return InvalidOid;
	if (!IsA(sift_strip_relabel(key), Var) || opno >= FirstNormalObjectId)
		return InvalidOid;
	opfuncid = get_opcode(opno);
	if (!OidIsValid(opfuncid) || !func_strict(opfuncid) || func_volatile(opfuncid) != PROVOLATILE_IMMUTABLE)
		return InvalidOid;
	if (!op_mergejoinable(opno, exprType(key)) && !op_hashjoinable(opno, exprType(key)))
		return InvalidOid;
	arrtype = get_array_type(val->consttype);
	if (!OidIsValid(arrtype))
		return InvalidOid;
	out->key = (Expr *) key;
	out->val = val;
	out->opno = opno;
	out->inputcollid = op->inputcollid;
	out->arrtype = arrtype;
	return opno;
}

static bool
same_or_eq_group(const OrEqTerm *a, const OrEqTerm *b)
{
	return a->opno == b->opno &&
		a->inputcollid == b->inputcollid &&
		a->val->consttype == b->val->consttype &&
		a->val->consttypmod == b->val->consttypmod &&
		a->val->constcollid == b->val->constcollid &&
		equal(a->key, b->key);
}

static uint32
hash_const_datum(Datum d, bool byval, int16 typlen)
{
	if (byval)
		return hash_bytes((const unsigned char *) &d, sizeof(Datum));
	if (typlen == -1)
	{
		struct varlena *v = PG_DETOAST_DATUM_PACKED(d);
		uint32		h = hash_bytes((const unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v));

		if ((Pointer) v != DatumGetPointer(d))
			pfree(v);
		return h;
	}
	if (typlen == -2)
	{
		const char *s = DatumGetCString(d);

		return hash_bytes((const unsigned char *) s, strlen(s));
	}
	return hash_bytes((const unsigned char *) DatumGetPointer(d), typlen);
}

static void
or_saop_add_unique(Datum d, bool typbyval, int16 typlen, uint32 nslots, int *slots, Datum *elems, bool *nulls, int *nelems)
{
	const uint32 mask = nslots - 1;
	const uint32 h0 = hash_const_datum(d, typbyval, typlen);

	for (uint32 probe = 0; probe < nslots; probe++)
	{
		const uint32 slot = (h0 + probe) & mask;

		if (slots[slot] < 0)
		{
			slots[slot] = *nelems;
			elems[*nelems] = d;
			nulls[*nelems] = false;
			(*nelems)++;
			return;
		}
		if (datumIsEqual(elems[slots[slot]], d, typbyval, typlen))
			return;
	}
}

/* Collapse a contiguous homogeneous run into `key = ANY(const_array)`, deduplicating bit-identical constants and preserving NULL. */
static Expr *
build_or_saop(const OrEqTerm *terms, int start, int count)
{
	const OrEqTerm *first = &terms[start];
	const Oid	elemtype = first->val->consttype;
	const int32 elemtypmod = first->val->consttypmod;
	const Oid	elemcollid = first->val->constcollid;
	int16		typlen;
	bool		typbyval;
	char		typalign;
	Datum	   *elems = palloc_array(Datum, count);
	bool	   *nulls = palloc_array(bool, count);
	uint32		nslots = pg_nextpower2_32((uint32) Max(count * 2, 8));
	int		   *slots = palloc_array(int, nslots);
	int			nelems = 0,
				dims,
				lbs = 1;
	bool		has_null = false;
	ArrayType  *arr;
	Const	   *arrconst;
	ScalarArrayOpExpr *saop;

	get_typlenbyvalalign(elemtype, &typlen, &typbyval, &typalign);
	memset(slots, -1, sizeof(int) * nslots);
	for (int k = 0; k < count; k++)
	{
		const Const *c = terms[start + k].val;

		if (c->constisnull)
		{
			if (!has_null)
			{
				has_null = true;
				elems[nelems] = (Datum) 0;
				nulls[nelems] = true;
				nelems++;
			}
			continue;
		}
		or_saop_add_unique(c->constvalue, typbyval, typlen, nslots, slots, elems, nulls, &nelems);
	}
	dims = nelems;
	arr = construct_md_array(elems, nulls, 1, &dims, &lbs, elemtype, typlen, typbyval, typalign);
	pfree(slots);
	pfree(nulls);
	pfree(elems);
	arrconst = makeConst(first->arrtype, elemtypmod, elemcollid, -1, PointerGetDatum(arr), false, false);
	saop = makeNode(ScalarArrayOpExpr);
	saop->opno = first->opno;
	saop->opfuncid = get_opcode(first->opno);
	saop->useOr = true;
	saop->inputcollid = first->inputcollid;
	saop->args = list_make2(first->key, arrconst);
	saop->location = -1;
	return (Expr *) saop;
}

/* Iteratively flatten nested OR_EXPRs left-to-right so deep parser chains cannot overflow the stack. */
static List *
flatten_or_terms(BoolExpr *root)
{
	List	   *stack = list_make1(root);
	List	   *terms = NIL;

	while (stack != NIL)
	{
		Node	   *cur = llast(stack);

		stack = list_delete_last(stack);
		if (IsA(cur, BoolExpr) && ((const BoolExpr *) cur)->boolop == OR_EXPR)
		{
			const List *args = ((const BoolExpr *) cur)->args;

			for (int i = list_length(args) - 1; i >= 0; i--)
				stack = lappend(stack, list_nth(args, i));
		}
		else
			terms = lappend(terms, cur);
	}
	return terms;
}

static Node *
normalize_or_clause(BoolExpr *root)
{
	List	   *terms = flatten_or_terms(root);
	const int	n = list_length(terms);
	OrEqTerm   *eqs;
	bool	   *is_eq;
	List	   *out = NIL;
	bool		collapsed = false;

	if (n < 2)
	{
		if (n == 1)
			normalize_or_node(linitial(terms));
		list_free(terms);
		return (Node *) root;
	}
	eqs = palloc_array(OrEqTerm, n);
	is_eq = palloc_array(bool, n);
	for (int i = 0; i < n; i++)
	{
		Node	   *term = list_nth(terms, i);

		is_eq[i] = OidIsValid(extract_or_eq(term, &eqs[i]));
		if (!is_eq[i])
			normalize_or_node(term);
	}
	for (int i = 0; i < n;)
	{
		int			j = i + 1;

		if (is_eq[i])
		{
			while (j < n && is_eq[j] && same_or_eq_group(&eqs[i], &eqs[j]))
				j++;
		}
		if (j - i >= 2)
		{
			out = lappend(out, build_or_saop(eqs, i, j - i));
			collapsed = true;
		}
		else
			out = lappend(out, list_nth(terms, i));
		i = j;
	}
	pfree(is_eq);
	pfree(eqs);
	list_free(terms);
	if (!collapsed)
	{
		list_free(out);
		return (Node *) root;
	}
	if (list_length(out) == 1)
	{
		Node	   *one = linitial(out);

		list_free(out);
		return one;
	}
	return (Node *) make_orclause(out);
}

static void
normalize_or_list(List *list)
{
	const int	n = list_length(list);

	for (int i = 0; i < n; i++)
	{
		ListCell   *lc = list_nth_cell(list, i);

		lfirst(lc) = normalize_or_node(lfirst(lc));
	}
}

static Node *
normalize_or_node(Node *n)
{
	if (n == NULL)
		return NULL;
	check_stack_depth();
	switch (nodeTag(n))
	{
		case T_BoolExpr:
			if (((const BoolExpr *) n)->boolop == OR_EXPR)
				return normalize_or_clause((BoolExpr *) n);
			normalize_or_list(((BoolExpr *) n)->args);
			return n;
		case T_BooleanTest:
			((BooleanTest *) n)->arg = (Expr *) normalize_or_node((Node *) ((BooleanTest *) n)->arg);
			return n;
		case T_List:
			normalize_or_list((List *) n);
			return n;
		case T_FromExpr:
			normalize_or_list(((FromExpr *) n)->fromlist);
			((FromExpr *) n)->quals = normalize_or_node(((FromExpr *) n)->quals);
			return n;
		case T_JoinExpr:
			{
				JoinExpr   *j = (JoinExpr *) n;

				j->larg = normalize_or_node(j->larg);
				j->rarg = normalize_or_node(j->rarg);
				j->quals = normalize_or_node(j->quals);
				return n;
			}
		case T_TargetEntry:
			((TargetEntry *) n)->expr = (Expr *) normalize_or_node((Node *) ((TargetEntry *) n)->expr);
			return n;
		case T_Aggref:
			normalize_or_list(((Aggref *) n)->args);
			((Aggref *) n)->aggfilter = (Expr *) normalize_or_node((Node *) ((Aggref *) n)->aggfilter);
			return n;
		case T_CaseExpr:
			{
				CaseExpr   *ce = (CaseExpr *) n;

				ce->arg = (Expr *) normalize_or_node((Node *) ce->arg);
				normalize_or_list(ce->args);
				ce->defresult = (Expr *) normalize_or_node((Node *) ce->defresult);
				return n;
			}
		case T_CaseWhen:
			{
				CaseWhen   *cw = (CaseWhen *) n;

				cw->expr = (Expr *) normalize_or_node((Node *) cw->expr);
				cw->result = (Expr *) normalize_or_node((Node *) cw->result);
				return n;
			}
		case T_CoalesceExpr:
			normalize_or_list(((CoalesceExpr *) n)->args);
			return n;
		case T_OpExpr:
			normalize_or_list(((OpExpr *) n)->args);
			return n;
		case T_FuncExpr:
			normalize_or_list(((FuncExpr *) n)->args);
			return n;
		case T_SubLink:
			{
				SubLink    *sl = (SubLink *) n;

				sl->testexpr = normalize_or_node(sl->testexpr);
				if (sl->subselect != NULL && IsA(sl->subselect, Query))
					normalize_or_query((Query *) sl->subselect);
				return n;
			}
		case T_Query:
			normalize_or_query((Query *) n);
			return n;
		default:
			return n;
	}
}

static void
normalize_or_query(Query *q)
{
	int			n;

	if (q == NULL)
		return;
	check_stack_depth();
	n = list_length(q->cteList);
	for (int i = 0; i < n; i++)
	{
		CommonTableExpr *cte = list_nth_node(CommonTableExpr, q->cteList, i);

		if (cte->ctequery != NULL && IsA(cte->ctequery, Query))
			normalize_or_query((Query *) cte->ctequery);
	}
	n = list_length(q->rtable);
	for (int i = 0; i < n; i++)
	{
		RangeTblEntry *rte = list_nth_node(RangeTblEntry, q->rtable, i);

		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			normalize_or_query(rte->subquery);
	}
	if (q->jointree != NULL)
		normalize_or_node((Node *) q->jointree);
	q->havingQual = normalize_or_node(q->havingQual);
	normalize_or_list(q->targetList);
}

void
sift_agg_normalize_or_membership(Query *q)
{
	normalize_or_query(q);
}
