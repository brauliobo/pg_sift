/*
 * agg/unnest/elem_quals.c - the quals of the element of an unnest (SiftAggExt.elem_where, agg/unnest/test.h): a comparison of a column of the element the scan decides, or a clause PostgreSQL's
 * evaluator runs on the elements the quals before it keep, in the order the executor of the statement runs them.
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/ht/ht.h"
#include "agg/filter/pg.h"
#include "agg/plan/int.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/late.h"
#include "agg/unnest/path.h"
#include "col/api/rel.h"

static bool
col_late(const AggPlan *p, int slot)
{
	return sift_agg_elem_late(sift_agg_ext_stream(p->xseed, p->elem_stream), slot);
}

/* the column of the element that n is, as the virtual attribute of its slot; a late one (the value of a member) when late_ok */
static Expr *
elem_var(const AggPlan *p, const Node *n, bool late_ok)
{
	SiftAggCol	col;

	if (n == NULL || !sift_agg_unnest_column((AggPlan *) p, (const Expr *) n, &col) || col.src != SAGG_SRC_ELEM || (!late_ok && col_late(p, col.slot)))
		return NULL;
	return (Expr *) makeVar(INDEX_VAR, SIFT_AGG_ELEM_VATT + col.slot, exprType(n), exprTypmod(n), exprCollation(n), 0);
}

typedef struct ElemReadsCtx
{
	AggPlan	   *p;
	int			in_short;
} ElemReadsCtx;

static Node *
elem_reads_mutator(Node *n, ElemReadsCtx *c)
{
	SiftAggCol	col;

	if (n == NULL || IsA(n, Var))
		return n;
	if (!(c->in_short > 0 && !c->p->in_filter_case && agg_node_may_raise(n)) &&
		sift_agg_unnest_column(c->p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return (Node *) makeVar(c->p->elem_rel->relid, SIFT_AGG_ELEM_VATT + col.slot, exprType(n), exprTypmod(n), exprCollation(n), 0);
	return sift_agg_short_mutator(n, (Node *(*)(Node *, void *)) elem_reads_mutator, c, c->p->root, &c->in_short);
}

Expr *
sift_agg_elem_reads_as_vars(AggPlan *p, Expr *e)
{
	ElemReadsCtx c = {.p = p};

	return p->elem_rel == NULL ? e : (Expr *) elem_reads_mutator((Node *) e, &c);
}

static bool
text_compares_bytes(const Node *n, Oid collation)
{
	return sift_agg_class(exprType(n)) != SAGG_C_TEXT || sift_text_bytes_equal(collation);
}

/* the kind column of the value of jsonb_each that n is (-1: none), as the virtual attribute of its slot */
static Expr *
each_kind_var(const AggPlan *p, const Node *n)
{
	const int	k = sift_agg_each_kind_slot((AggPlan *) p, n);

	return k < 0 ? NULL : (Expr *) makeVar(INDEX_VAR, SIFT_AGG_ELEM_VATT + k, INT8OID, -1, InvalidOid, 0);
}

/*
 * value = 'null'::jsonb or value <> 'null'::jsonb of jsonb_each, either way round, as the test of the kind of the value: no cast, so no element raises; IS DISTINCT FROM is not one, a value a
 * LEFT JOIN extends with NULL being distinct from 'null'
 */
static Expr *
each_jnull_qual(const AggPlan *p, const OpExpr *op)
{
	const Oid	fn = get_opcode(op->opno);
	const Node *l,
			   *r;
	const Const *c;
	int			k;

	if ((fn != F_JSONB_EQ && fn != F_JSONB_NE) || list_length(op->args) != 2)
		return NULL;
	l = linitial(op->args);
	r = lsecond(op->args);
	c = (const Const *) (IsA(l, Const) ? l : r);
	if (!IsA(c, Const) || c->constisnull || sift_agg_json_type(c->constvalue) != jbvNull || (k = sift_agg_each_kind_slot((AggPlan *) p, IsA(l, Const) ? r : l)) < 0)
		return NULL;
	return sift_agg_unnest_cmp_pred(k, INT8OID, fn == F_JSONB_EQ ? SCMP_EQ : SCMP_NE, Int64GetDatum(SIFT_ELEM_KIND_JNULL));
}

static bool
numeric_cmp_op(Oid fid, bool flip, SiftCmpOp *op)
{
	switch (fid)
	{
		case F_NUMERIC_EQ: *op = SCMP_EQ; return true;
		case F_NUMERIC_NE: *op = SCMP_NE; return true;
		case F_NUMERIC_LT: *op = flip ? SCMP_GT : SCMP_LT; return true;
		case F_NUMERIC_LE: *op = flip ? SCMP_GE : SCMP_LE; return true;
		case F_NUMERIC_GT: *op = flip ? SCMP_LT : SCMP_GT; return true;
		case F_NUMERIC_GE: *op = flip ? SCMP_LE : SCMP_GE; return true;
		default: return false;
	}
}

/* (kv.v)::numeric <cmp> <int_const> on a float8-shredded jsonb_each map: exact via shredder integer invariant + SAGG_V_NUMERIC heap decode */
static Expr *
each_numeric_qual(const AggPlan *p, const OpExpr *op)
{
	SiftAggXElem *el = p->xseed != NULL ? unconstify(SiftAggXElem *, sift_agg_ext_stream(p->xseed, p->elem_stream)) : NULL;
	const Node *l, *r, *lhs;
	const Const *c;
	const FuncExpr *fe;
	const Var  *v;
	bool		flip;
	SiftCmpOp	cmp;
	int64		ival;

	if (p->is_table || el == NULL || el->fn != SAGG_E_EACH || el->col_type[1] != FLOAT8OID ||
		(el->vread != SAGG_V_NONE && el->vread != SAGG_V_NUMERIC) || list_length(op->args) != 2)
		return NULL;
	l = linitial(op->args);
	r = lsecond(op->args);
	flip = IsA(l, Const) && !IsA(r, Const);
	lhs = flip ? r : l;
	c = (const Const *) (flip ? l : r);
	if (!IsA(c, Const) || c->constisnull || c->consttype != NUMERICOID ||
		!numeric_cmp_op(get_opcode(op->opno), flip, &cmp))
		return NULL;
	if (!IsA(lhs, FuncExpr))
		return NULL;
	fe = (const FuncExpr *) lhs;
	if (fe->funcid != F_NUMERIC_JSONB || list_length(fe->args) != 1 || !IsA(linitial(fe->args), Var))
		return NULL;
	v = (const Var *) linitial(fe->args);
	if (v->varno != p->elem_rel->relid || v->varlevelsup != 0 || v->varattno != 2 || v->vartype != JSONBOID)
		return NULL;
	if (!sift_col_numeric_key_exact(0, c->constvalue, &ival) ||
		ival <= -(INT64CONST(1) << 52) || ival >= (INT64CONST(1) << 52))
		return NULL;
	el->vread = SAGG_V_NUMERIC;
	return sift_agg_unnest_cmp_pred(1, FLOAT8OID, cmp, Float8GetDatum((double) ival));
}

/*
 * a comparison of a column of the element with a constant, an IN list of constants, a null test or IS DISTINCT FROM a constant, over the virtual attribute of the column; the tests of the value of
 * jsonb_each for a JSON null; or an AND, OR or NOT of such tests
 */
static Expr *
elem_qual(const AggPlan *p, Node *clause, bool allow_param)
{
	Expr	   *tests = IsA(clause, OpExpr) ? each_jnull_qual(p, (const OpExpr *) clause) : NULL;

	if (tests == NULL && IsA(clause, OpExpr))
		tests = each_numeric_qual(p, (const OpExpr *) clause);

	if (tests != NULL)
		return tests;
	if (IsA(clause, DistinctExpr) && (tests = sift_agg_distinct_tests((const DistinctExpr *) clause)) != NULL)
		return elem_qual(p, (Node *) tests, allow_param);
	if (IsA(clause, BoolExpr))
	{
		BoolExpr   *q = copyObject((BoolExpr *) clause);
		List	   *args = NIL;

		foreach_ptr(Node, a, q->args)
		{
			Expr	   *t = elem_qual(p, a, allow_param);

			if (t == NULL)
				return NULL;
			args = lappend(args, t);
		}
		q->args = args;
		return (Expr *) q;
	}
	if (IsA(clause, OpExpr) && list_length(((OpExpr *) clause)->args) == 2)
	{
		OpExpr	   *q = copyObject((OpExpr *) clause);
		Node	   *l = linitial(q->args),
				   *r = lsecond(q->args);
		Expr	   *var;

		if (IsA(l, Const) && !IsA(r, Const))
		{
			q->opno = get_commutator(q->opno);
			if (!OidIsValid(q->opno))
				return NULL;
			q->opfuncid = get_opcode(q->opno);
			l = lsecond(q->args);
			r = linitial(q->args);
		}
		if ((var = elem_var(p, l, true)) == NULL || !IsA(r, Const) || !text_compares_bytes(l, q->inputcollid))
			return NULL;
		q->args = list_make2(var, r);
		return (Expr *) q;
	}
	if (IsA(clause, ScalarArrayOpExpr) && list_length(((ScalarArrayOpExpr *) clause)->args) == 2)
	{
		ScalarArrayOpExpr *q = copyObject((ScalarArrayOpExpr *) clause);
		Expr	   *var = elem_var(p, linitial(q->args), true);
		const Node *rhs = lsecond(q->args);

		if (var == NULL || !text_compares_bytes(linitial(q->args), q->inputcollid))
			return NULL;
		if (!IsA(rhs, Const) && !(allow_param && q->useOr && IsA(rhs, Param)))
			return NULL;
		linitial(q->args) = var;
		return (Expr *) q;
	}
	if (IsA(clause, NullTest) && !((NullTest *) clause)->argisrow)
	{
		NullTest   *q = copyObject((NullTest *) clause);
		Expr	   *var = sift_agg_each_value(p, (Node *) q->arg) ? each_kind_var(p, (Node *) q->arg) : elem_var(p, (Node *) q->arg, true);

		if (var == NULL)
			return NULL;
		q->arg = var;
		return (Expr *) q;
	}
	return NULL;
}

Expr *
sift_agg_unnest_elem_qual(const AggPlan *p, Node *clause)
{
	return elem_qual(p, clause, false);
}

Expr *
sift_agg_unnest_exists_qual(const AggPlan *p, Node *clause)
{
	return elem_qual(p, clause, true);
}

/*
 * a clause over the columns of the element that no comparison of the scan says (a regex, a function, another operator): a step PostgreSQL's evaluator runs on the elements the steps before it keep,
 * as (the clause over the inputs of SIFT_AGG_PGX_RELID, the slot and the type of each input); NULL when it reads anything but columns the element has before its quals, or needs the node to run
 */
/* each column of the element in n (a member `e ->> 'k'` too) as a column of the lateral relation numbered by its virtual attribute, the input of the step it is */
static Node *
elem_cols_mutator(Node *n, const AggPlan *p)
{
	const Var  *e = n == NULL || IsA(n, Var) ? NULL : (const Var *) elem_var(p, n, false);

	if (e != NULL)
		return (Node *) makeVar(p->elem_rel->relid, e->varattno, e->vartype, e->vartypmod, e->varcollid, 0);
	return expression_tree_mutator(n, elem_cols_mutator, (void *) p);
}

static Node *
elem_pg_step(const AggPlan *p, Expr *clause)
{
	List	   *vars,
			   *ints = NIL;

	clause = (Expr *) elem_cols_mutator((Node *) clause, p);
	if (!sift_agg_pgexpr_plan_ok(p->root, clause) || sift_agg_pgexpr_exec((const Node *) clause) ||
		!sift_agg_pgexpr_vars(clause, p->elem_rel->relid, 0, &vars) || vars == NIL)
		return NULL;
	foreach_node(Var, v, vars)
	{
		const Var  *e = v->varattno >= SIFT_AGG_ELEM_VATT ? v : (const Var *) elem_var(p, (const Node *) v, false);

		if (e == NULL || !sift_agg_type_native(v->vartype))
			return NULL;
		ints = lappend_int(lappend_int(ints, e->varattno - SIFT_AGG_ELEM_VATT), (int) v->vartype);
	}
	return (Node *) list_make2(sift_agg_pgexpr_renumber(clause, p->elem_rel->relid, 0, vars), ints);
}

/* the qual of the element as a comparison the scan decides (one its clause compiles), else NULL; late: it reads a late column */
static bool sift_agg_unnest_elem_clause(MemoryContext cx, const List *quals, SiftClause *out, int *col, int *nvec);

static Node *
elem_native_step(const AggPlan *p, Node *clause, bool *late)
{
	Expr	   *q = elem_qual(p, clause, false);
	SiftClause *compiled = palloc(sizeof(SiftClause));
	int			col[SIFT_AGG_MAX_FCOLS],
				nvec;

	if (q == NULL || !sift_agg_unnest_elem_clause(CurrentMemoryContext, list_make1(q), compiled, col, &nvec))
		return NULL;
	for (int i = 0; i < nvec; i++)
		*late |= col_late(p, col[i]);
	return (Node *) q;
}

/* every dimension keeps the rows no fact row matches: the table and its unnest are the input of the joins, whose rows its quals decide before any join reads one */
static bool
input_of_joins(const SiftAggExt *x)
{
	for (int d = 0; d < x->ndims; d++)
		if (!sift_star_preserves_dim(x->dim[d].mode))
			return false;
	return true;
}

static bool
agg_refused_elem(const AggPlan *p, const char *detail)
{
	if (sift_agg_arms_noted())
		sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_WHERE, detail, p->rel->tuples);
	return false;
}

/* value IS NOT NULL of jsonb_each: true of every member */
static bool
each_value_not_null(const AggPlan *p, const Node *clause)
{
	const NullTest *t = (const NullTest *) clause;

	return IsA(clause, NullTest) && t->nulltesttype == IS_NOT_NULL && !t->argisrow && sift_agg_each_value(p, (const Node *) t->arg);
}

bool
sift_agg_unnest_elem_quals(AggPlan *p)
{
	List	   *steps = NIL;
	bool		late = false,
				pg = false;

	if (p->elem_rel == NULL)
		return true;
	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, p->elem_rel->baserestrictinfo))
	{
		Node	   *q;

		if (each_value_not_null(p, (Node *) ri->clause))
			continue;
		q = ri->pseudoconstant ? NULL : elem_native_step(p, (Node *) ri->clause, &late);
		if (q == NULL && (ri->pseudoconstant || (q = elem_pg_step(p, ri->clause)) == NULL))
			return agg_refused_elem(p, "a condition of the elements of the lateral function is not one the scan tests: a comparison of their columns with constants, "
								   "or of the value of jsonb_each with 'null'::jsonb");
		pg |= IsA(q, List);
		steps = lappend(steps, q);
	}
	/* a member whose cast raises is tested by PostgreSQL's evaluator (sift_agg_late_keep): no step of it may raise first, and no join may drop its row first */
	if (late && (pg || !input_of_joins(p->xseed)))
		return agg_refused_elem(p, "a condition of the elements reads a cast of their value that can raise, beside a condition PostgreSQL evaluates or a join that drops elements first");
	p->xseed->elem_where = steps;
	p->xseed->late_where = late ? sift_agg_late_where_plan(p) : NIL;
	return true;
}

bool
sift_agg_unnest_elem_clause_exec(MemoryContext cx, const List *quals, ParamListInfo params, EState *estate, bool allow_unbound,
								 SiftClause *out, int *col, int *nvec)
{
	SiftAggSpec	tmp = {0};

	if (!sift_agg_clause_make_exec(cx, quals, &tmp, params, estate, allow_unbound, out))
		return false;
	for (int i = 0; i < tmp.nfcols; i++)
		col[i] = tmp.fcol[i].attno - SIFT_AGG_ELEM_VATT;
	*nvec = tmp.nfcols;
	return true;
}

static bool
sift_agg_unnest_elem_clause(MemoryContext cx, const List *quals, SiftClause *out, int *col, int *nvec)
{
	return sift_agg_unnest_elem_clause_exec(cx, quals, NULL, NULL, false, out, col, nvec);
}

