/*
 * agg/join/period.c - the dimension of periods a point of the fact row is probed in (agg/join/period.h): a range of the dimension that holds the point (fact.col <@ dim.range,
 * dim.range @> fact.col), or a lower and an upper bound of the dimension the point lies between (BETWEEN, fact.col >= dim.lo AND fact.col < dim.hi), whose range the plan of the
 * dimension computes. An inner join multiplies a row by the periods that hold it (SAGG_J_RANGE_SMALL), a LEFT join keeps the row no period holds, a semi or anti join keeps it by
 * whether one does, a join that preserves the periods adds those no row falls in.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/expr/pg.h"
#include "agg/join/period.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/safety.h"

/* the range type of the elements whose bounds and probes fit in int64 (InvalidOid: none), and its constructor of two bounds and their flags */
static Oid
range_of(Oid elem, Oid *ctor)
{
	switch (elem)
	{
		case DATEOID:
			*ctor = F_DATERANGE_DATE_DATE_TEXT;
			return DATERANGEOID;
		case INT4OID:
			*ctor = F_INT4RANGE_INT4_INT4_TEXT;
			return INT4RANGEOID;
		case INT8OID:
			*ctor = F_INT8RANGE_INT8_INT8_TEXT;
			return INT8RANGEOID;
		case TIMESTAMPOID:
			*ctor = F_TSRANGE_TIMESTAMP_TIMESTAMP_TEXT;
			return TSRANGEOID;
		case TIMESTAMPTZOID:
			*ctor = F_TSTZRANGE_TIMESTAMPTZ_TIMESTAMPTZ_TEXT;
			return TSTZRANGEOID;
		default:
			*ctor = InvalidOid;
			return InvalidOid;
	}
}

static SiftAggJoinMode
period_mode(SiftAggJoinMode mode)
{
	switch (mode)
	{
		case SAGG_J_INNER_EQUI:
			return SAGG_J_RANGE_SMALL;
		case SAGG_J_LEFT_EQUI:
			return SAGG_J_RANGE_LEFT;
		case SAGG_J_SEMI_EQUI:
			return SAGG_J_RANGE_SEMI;
		case SAGG_J_ANTI_EQUI:
			return SAGG_J_RANGE_ANTI;
		case SAGG_J_RIGHT_EQUI:
			return SAGG_J_RANGE_RIGHT;
		default:
			return 0;
	}
}

static SiftAggJoinMode
equi_mode(SiftAggJoinMode mode)
{
	switch (mode)
	{
		case SAGG_J_RANGE_SMALL:
			return SAGG_J_INNER_EQUI;
		case SAGG_J_RANGE_LEFT:
			return SAGG_J_LEFT_EQUI;
		case SAGG_J_RANGE_SEMI:
			return SAGG_J_SEMI_EQUI;
		case SAGG_J_RANGE_ANTI:
			return SAGG_J_ANTI_EQUI;
		default:
			return SAGG_J_RIGHT_EQUI;
	}
}

/* the dimension of the column of, probed by the column col of the fact table: a join of a period form with no key yet, of which the clause is a condition */
static SiftAggJoinDim *
period_dim(SiftAggJoinShape *sh, const RestrictInfo *ri, const Var *col, int dim)
{
	SiftAggJoinDim *d;

	if (col == NULL || dim < 0 || sift_agg_join_role(sh, col) != ROLE_FACT)
		return NULL;
	d = &sh->dim[dim];
	return period_mode(d->mode) != 0 && d->nkeys == 0 && sift_agg_join_clause_level_ok(ri, d->mode) ? d : NULL;
}

static void
set_period(SiftAggJoinDim *d, const Var *col, const Var *key, const Node *kexpr)
{
	d->mode = period_mode(d->mode);
	d->probe[0] = (const Node *) col;
	d->key[0] = key;
	d->kexpr[0] = kexpr;
	d->nkeys = 1;
}

bool
sift_agg_join_place_period(SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const OpExpr *op = (const OpExpr *) ri->clause;
	const bool	holds = IsA(op, OpExpr) && op->opno == OID_RANGE_CONTAINS_ELEM_OP;
	const Var  *col,
			   *range;
	SiftAggJoinDim *d;
	Oid			ctor;

	if (!IsA(op, OpExpr) || (!holds && op->opno != OID_RANGE_ELEM_CONTAINED_OP))
		return false;
	col = sift_agg_plain_var(holds ? lsecond(op->args) : linitial(op->args));
	range = sift_agg_plain_var(holds ? linitial(op->args) : lsecond(op->args));
	if (range == NULL || (d = period_dim(sh, ri, col, sift_agg_join_role(sh, range))) == NULL || range_of(col->vartype, &ctor) != range->vartype)
		return false;
	set_period(d, col, range, NULL);
	d->range = (RestrictInfo *) ri;
	return true;
}

/* A bound of a column of the fact table by a dimension expression, read as col < of (upper) or col > of, inclusive or not */
typedef struct Bound
{
	const Var  *col;
	const Node *of;
	int			dim;
	bool		upper;
	bool		inc;
} Bound;

/* The period key is projected on top of the dimension path, after its scan restrictions. */
static bool
bound_raises(PlannerInfo *root, const RelOptInfo *rel, Node *of)
{
	List	   *quals = NIL;
	bool		raises;

	if (root == NULL)
		return agg_node_may_raise(of);
	if (rel != NULL && rel->reloptkind == RELOPT_BASEREL && !agg_planned_rinfos_may_raise(root, rel->baserestrictinfo))
		quals = extract_actual_clauses(rel->baserestrictinfo, false);
	raises = agg_planned_expr_may_raise_after(root, of, (Node *) quals);
	list_free(quals);
	return raises;
}

/* the single dimension whose columns every Var of of reads, all present in its target and safe to compute per dimension row; -1 for any other expression */
static int
bound_dim(PlannerInfo *root, const SiftAggJoinShape *sh, const Node *of)
{
	const Var  *v = sift_agg_plain_var(of);
	List	   *vars;
	int			dim = -1;

	if (v != NULL)
		return v->varlevelsup == 0 ? sift_agg_join_role(sh, v) : -1;
	if (contain_volatile_functions((Node *) of) || !sift_agg_pgexpr_plan_ok(NULL, (const Expr *) of))
		return -1;
	vars = pull_var_clause(unconstify(Node *, of), PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return -1;
	foreach_node(Var, rv, vars)
	{
		const int	r = rv->varlevelsup == 0 ? sift_agg_join_role(sh, rv) : -1;

		if (r < 0 || (dim >= 0 && r != dim) || (sh->dim[r].rel != NULL && !sift_agg_in_target(sh->dim[r].rel, rv)))
		{
			list_free(vars);
			return -1;
		}
		dim = r;
	}
	list_free(vars);
	return bound_raises(root, sh->dim[dim].rel, unconstify(Node *, of)) ? -1 : dim;
}

static bool
bound_of(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri, Bound *b)
{
	const OpExpr *op = (const OpExpr *) ri->clause;
	const Node *l,
			   *r;
	const Var  *lc,
			   *rc,
			   *col;
	const Node *of;
	Oid			ctor;
	int			strategy,
				dim;
	bool		commuted = false;

	if (!IsA(op, OpExpr) || list_length(op->args) != 2)
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	lc = sift_agg_plain_var(l);
	rc = sift_agg_plain_var(r);
	if (rc != NULL && sift_agg_join_role(sh, rc) == ROLE_FACT)
	{
		col = rc;
		of = lc != NULL ? (const Node *) lc : l;
		commuted = true;
	}
	else if (lc != NULL && sift_agg_join_role(sh, lc) == ROLE_FACT)
	{
		col = lc;
		of = rc != NULL ? (const Node *) rc : r;
	}
	else
		return false;
	if (col->vartype != exprType(of) || !OidIsValid(range_of(col->vartype, &ctor)) || (dim = bound_dim(root, sh, of)) < 0)
		return false;
	strategy = get_op_opfamily_strategy(op->opno, lookup_type_cache(col->vartype, TYPECACHE_BTREE_OPFAMILY)->btree_opf);
	if (commuted && strategy != 0)
		strategy = BTCommuteStrategyNumber(strategy);
	*b = (Bound) {
		.col = col,
		.of = of,
		.dim = dim,
		.upper = strategy == BTLessStrategyNumber || strategy == BTLessEqualStrategyNumber,
		.inc = strategy == BTLessEqualStrategyNumber || strategy == BTGreaterEqualStrategyNumber,
	};
	return b->upper || strategy == BTGreaterStrategyNumber || strategy == BTGreaterEqualStrategyNumber;
}

bool
sift_agg_join_place_bound(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	Bound		b;
	SiftAggJoinDim *d;

	if (!bound_of(root, sh, ri, &b) || (d = period_dim(sh, ri, b.col, b.dim)) == NULL || d->bound[b.upper] != NULL)
		return false;
	d->bound[b.upper] = ri;
	return true;
}

static Expr *
compare(Oid type, int strategy, const Node *a, const Node *b)
{
	const Oid	opno = get_opfamily_member(lookup_type_cache(type, TYPECACHE_BTREE_OPFAMILY)->btree_opf, type, type, strategy);

	OpExpr	   *e = (OpExpr *) make_opclause(opno, BOOLOID, false, (Expr *) copyObject(a), (Expr *) copyObject(b), InvalidOid, InvalidOid);

	set_opfuncid(e);
	return (Expr *) e;
}

static Node *
range_call(const Bound *lo, Node *lower, Node *upper, const char *flags)
{
	Oid			ctor;
	const Oid	range = range_of(lo->col->vartype, &ctor);

	return (Node *) makeFuncExpr(ctor, range, list_make3(lower, upper, makeConst(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, CStringGetTextDatum(flags), false, false)), InvalidOid,
								 DEFAULT_COLLATION_OID, COERCE_EXPLICIT_CALL);
}

static CaseWhen *
arm(Expr *cond, Node *result)
{
	CaseWhen   *w = makeNode(CaseWhen);

	w->expr = cond;
	w->result = (Expr *) result;
	w->location = -1;
	return w;
}

static Const *
date_const(DateADT d)
{
	return makeConst(DATEOID, -1, InvalidOid, 4, DateADTGetDatum(d), false, true);
}

/* WHEN the bounds hold a point AND the bound of is the date: what the range constructor cannot take as is */
static Expr *
at_date(const Bound *lo, const Bound *hi, const Bound *of, DateADT d)
{
	return make_andclause(list_make2(compare(DATEOID, lo->inc ? BTLessEqualStrategyNumber : BTLessStrategyNumber, lo->of, (Node *) hi->of),
									 compare(DATEOID, BTEqualStrategyNumber, of->of, (Node *) date_const(d))));
}

/*
 * the period of the bounds: NULL when one is NULL or the bounds hold no point in the order the range constructor needs (PostgreSQL's comparisons then match no row, where the constructor
 * would raise). The canonical form of a range past the largest value of its type raises: the inclusive upper bound of the largest integer is no bound, the inclusive upper bound of the
 * largest finite date is 'infinity' excluded, and above an exclusive lower bound of that date is only 'infinity'
 */
static Node *
bounds_range(const Bound *lo, const Bound *hi)
{
	const Oid	type = lo->col->vartype;
	Oid			ctor;
	const DateADT last = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
	const char	flags[3] = {lo->inc ? '[' : '(', hi->inc ? ']' : ')', '\0'};
	Node	   *upper = (Node *) copyObject(hi->of);
	CaseExpr   *c = makeNode(CaseExpr);

	if (hi->inc && (type == INT4OID || type == INT8OID))
	{
		NullIfExpr *n = (NullIfExpr *) compare(type, BTEqualStrategyNumber, hi->of, (Node *) makeConst(type, -1, InvalidOid, type == INT4OID ? 4 : 8,
																					type == INT4OID ? Int32GetDatum(PG_INT32_MAX) : Int64GetDatum(PG_INT64_MAX), false, true));

		NodeSetTag(n, T_NullIfExpr);
		n->opresulttype = type;
		upper = (Node *) n;
	}
	c->casetype = range_of(type, &ctor);
	if (type == DATEOID && !lo->inc)
		c->args = lappend(c->args, arm(at_date(lo, hi, lo, last), hi->inc ? range_call(lo, (Node *) date_const(DATEVAL_NOEND), (Node *) date_const(DATEVAL_NOEND), "[]") :
									   (Node *) makeNullConst(c->casetype, -1, InvalidOid)));
	if (type == DATEOID && hi->inc)
		c->args = lappend(c->args, arm(at_date(lo, hi, hi, last), range_call(lo, (Node *) copyObject(lo->of), (Node *) date_const(DATEVAL_NOEND), lo->inc ? "[)" : "()")));
	c->args = lappend(c->args, arm(compare(type, lo->inc ? BTLessEqualStrategyNumber : BTLessStrategyNumber, lo->of, (Node *) hi->of),
								   range_call(lo, (Node *) copyObject(lo->of), upper, flags)));
	c->defresult = (Expr *) makeNullConst(c->casetype, -1, InvalidOid);
	c->location = -1;
	return (Node *) c;
}

/* the dimension of a lower and an upper bound of one column is the periods between them */
static bool
pair(PlannerInfo *root, SiftAggJoinDim *d, const SiftAggJoinShape *sh)
{
	Bound		lo,
				hi;
	Node	   *kexpr;

	if (d->nkeys != 0 || d->bound[0] == NULL || d->bound[1] == NULL || !bound_of(root, sh, d->bound[0], &lo) || !bound_of(root, sh, d->bound[1], &hi) || !equal(lo.col, hi.col))
		return false;
	kexpr = bounds_range(&lo, &hi);
	if (!sift_agg_pgexpr_plan_ok(NULL, (const Expr *) kexpr))
		return false;
	set_period(d, lo.col, makeVar(bms_next_member(d->rels, -1), InvalidAttrNumber, exprType(kexpr), -1, InvalidOid, 0), kexpr);
	return true;
}

/* the dimension of a range back to the join it was: no key, as a period is its only one, and the range a condition of its pairs */
static RestrictInfo *
unperiod(SiftAggJoinDim *d)
{
	RestrictInfo *range = d->range;

	Assert(d->nkeys == 1);
	d->nkeys = 0;
	d->mode = equi_mode(d->mode);
	d->range = NULL;
	return range;
}

/* a condition of the ON clause of the dimension beside its range: one placed there, or a bound placed before the range took the dimension */
static bool
has_on(const SiftAggJoinDim *d)
{
	return d->on != NIL || (d->bound[0] != NULL && !d->bound[0]->is_pushed_down) || (d->bound[1] != NULL && !d->bound[1]->is_pushed_down);
}

/* keep any unpaired bound or unperiodized range in its original joininfo order relative to other ON/residual clauses */
static List *
order_by_seen(List *list, const List *seen)
{
	List	   *ordered = NIL;

	if (list_length(list) < 2)
		return list;
	foreach_node(RestrictInfo, ri, seen)
		if (list_member_ptr(list, ri))
			ordered = lappend(ordered, ri);
	list_free(list);
	return ordered;
}

/*
 * the periods of the dimensions. A range with conditions of its own in the ON clause is a join again, and those conditions are placed again: an equality a period kept from being a key is one
 */
bool
sift_agg_join_make_periods(PlannerInfo *root, SiftAggJoinShape *sh, bool (*place) (PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri), const List *seen)
{
	bool		reordered = false;

	for (int i = 0; i < sh->nd; i++)
	{
		SiftAggJoinDim *d = &sh->dim[i];
		RestrictInfo *range = d->range != NULL && has_on(d) ? unperiod(d) : NULL,
				   *lo = d->bound[0],
				   *hi = d->bound[1];
		List	   *on = range != NULL ? d->on : NIL;

		if (range != NULL)
			d->on = NIL;
		if (d->on == NIL && range == NULL && pair(root, d, sh))
			lo = hi = NULL;
		d->range = d->bound[0] = d->bound[1] = NULL;
		foreach_node(RestrictInfo, ri, on)
			if (!place(root, sh, ri))
				return false;
		if ((range != NULL && !place(root, sh, range)) || (lo != NULL && !place(root, sh, lo)) || (hi != NULL && !place(root, sh, hi)))
			return false;
		reordered |= range != NULL || lo != NULL || hi != NULL;
	}
	if (reordered && seen != NIL)
	{
		sh->resid = order_by_seen(sh->resid, seen);
		for (int i = 0; i < sh->nd; i++)
			sh->dim[i].on = order_by_seen(sh->dim[i].on, seen);
	}
	return true;
}
