/*
 * agg/scope/periods.c - the periods of a scope read: the facts joined to the rows of a VALUES list by windows of their time leaf (`JOIN (VALUES (1, s1, e1), (2, s2, e2)) p(n, s, e) ON f.t
 * BETWEEN p.s AND p.e`), or limited to an OR of windows of the time leaf whose arms do not meet (`f.t BETWEEN a AND b OR f.t BETWEEN c AND d`), grouped by labels that tell the periods apart:
 * columns of the VALUES, or a CASE of comparisons of the time leaf with constants that holds one result over each arm. The summary is read once a period (the window of the period and the
 * windows of the WHERE), and the tuples of a period carry its labels. A fact in two rows of the VALUES counts in both, as the join counts it; the arms of the OR count it once, as they never meet.
 */
/* check-memory: allow-allocs the periods of one statement, at most SCOPE_PERIODS_MAX */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "core/limits.h"
#include "core/opclass.h"

/* One side of the interval of the time leaf an arm keeps: the bound, and whether the bound itself is out */
typedef struct PeriodBound
{
	bool		has;
	bool		strict;
	Datum		v;
} PeriodBound;

typedef struct PeriodSpan
{
	PeriodBound lo;
	PeriodBound hi;
	FmgrInfo	cmp;
} PeriodSpan;

/* A label whose equal values have equal images: the tuples of two periods are one group exactly when their labels are the same bytes */
static bool
label_type_ok(Oid type, Oid coll)
{
	if (type == INT2OID || type == INT4OID || type == INT8OID || type == BOOLOID || type == DATEOID || type == TIMESTAMPOID || type == TIMESTAMPTZOID)
		return true;
	return (type == TEXTOID || type == VARCHAROID) && (!OidIsValid(coll) || get_collation_isdeterministic(coll));
}

static bool
time_var(const ScopePlan *p, const Node *n)
{
	return IsA(n, Var) && sift_agg_scope_index_col(p, (const Var *) n) == p->layout.time_col;
}

/* `t op C` of the time leaf and a constant of its type, by an order operator of its btree family: the strategy as the time leaf is on the left (0: not one) */
static int
case_test(const ScopePlan *p, const Node *n, const Const **c)
{
	const OpExpr *op = IsA(n, OpExpr) && list_length(((const OpExpr *) n)->args) == 2 ? (const OpExpr *) n : NULL;
	const Node *l = op != NULL ? sift_agg_strip_relabel(linitial(op->args)) : NULL;
	const Node *r = op != NULL ? sift_agg_strip_relabel(lsecond(op->args)) : NULL;
	Oid			opno = op != NULL ? op->opno : InvalidOid;
	int			strat;

	if (op == NULL)
		return 0;
	if (!time_var(p, l))
	{
		const Node *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!time_var(p, l) || !IsA(r, Const) || ((const Const *) r)->constisnull || exprType(r) != exprType(l) || !OidIsValid(opno))
		return 0;
	strat = get_op_opfamily_strategy(opno, sift_default_btree_opfamily(exprType(l)));
	*c = (const Const *) r;
	return strat == BTEqualStrategyNumber ? 0 : strat;
}

/* CASE WHEN t op C THEN c1 ... ELSE cn END of the time leaf, with constant results: a label when each arm sees one of the results */
static bool
case_label(const ScopePlan *p, const Node *n)
{
	const CaseExpr *ce = IsA(n, CaseExpr) ? (const CaseExpr *) n : NULL;
	const Const *c;

	if (ce == NULL || ce->arg != NULL || (ce->defresult != NULL && !IsA(ce->defresult, Const)) || !label_type_ok(ce->casetype, ce->casecollid))
		return false;
	foreach_node(CaseWhen, w, ce->args)
		if (!IsA(w->result, Const) || case_test(p, (const Node *) w->expr, &c) == 0)
			return false;
	return true;
}

static bool
values_label(const ScopePlan *p, const Node *n)
{
	return IsA(n, Var) && ((const Var *) n)->varno == p->period_rel->relid && ((const Var *) n)->varlevelsup == 0 && ((const Var *) n)->varattno > 0 &&
		label_type_ok(((const Var *) n)->vartype, ((const Var *) n)->varcollid);
}

int
sift_agg_scope_period_col(ScopePlan *p, const Node *n)
{
	foreach_ptr(Node, e, p->period_exprs)
		if (equal(e, n))
			return SCOPE_COL_PERIOD - foreach_current_index(e);
	if (p->spec.nperiods > 0 || list_length(p->period_exprs) == SCOPE_PERIOD_LABELS_MAX ||
		!(p->period_rel != NULL ? values_label(p, n) : p->period_or != NULL && case_label(p, n)))
		return 0;
	p->period_exprs = lappend(p->period_exprs, (Node *) n);
	return SCOPE_COL_PERIOD - (list_length(p->period_exprs) - 1);
}

void
sift_agg_scope_periods_begin(ScopePlan *p)
{
	if (p->period_or != NULL)
		return;
	foreach_node(RestrictInfo, ri, p->fact->baserestrictinfo)
		if (is_orclause(ri->clause) && list_length(((BoolExpr *) ri->clause)->args) <= SCOPE_PERIODS_MAX)
		{
			p->period_or = ri->clause;
			return;
		}
}

typedef struct ValuesRow
{
	Index		varno;
	List	   *row;
	bool		ok;
} ValuesRow;

static Node *
values_mutator(Node *n, ValuesRow *v)
{
	if (n != NULL && IsA(n, Var) && ((Var *) n)->varno == v->varno && ((Var *) n)->varlevelsup == 0)
	{
		Node	   *c = ((Var *) n)->varattno > 0 ? list_nth(v->row, ((Var *) n)->varattno - 1) : NULL;

		v->ok &= c != NULL && IsA(c, Const) && exprType(c) == ((Var *) n)->vartype;
		return v->ok ? copyObject(c) : n;
	}
	return expression_tree_mutator(n, values_mutator, v);
}

/* Every expression in every row of the VALUES is a constant */
static bool
values_all_safe(const RangeTblEntry *rte)
{
	foreach_ptr(List, row, rte->values_lists)
		foreach_ptr(Node, expr, row)
			if (!IsA(expr, Const))
				return false;
	return true;
}

/* The rows of the VALUES, constants each: the join clauses of the facts with a row's constants in place of its columns */
static List *
values_periods(ScopePlan *p)
{
	const RangeTblEntry *rte = planner_rt_fetch(p->period_rel->relid, p->root);
	List	   *periods = NIL;

	if (!values_all_safe(rte))
		return NIL;
	foreach_ptr(List, row, rte->values_lists)
	{
		ValuesRow	v = {.varno = p->period_rel->relid,.row = row,.ok = true};
		List	   *quals = NIL;

		foreach_node(RestrictInfo, ri, p->fact->joininfo)
			if (bms_is_member(p->period_rel->relid, ri->required_relids))
				quals = lappend(quals, values_mutator((Node *) ri->clause, &v));
		if (!v.ok || quals == NIL)
			return NIL;
		periods = lappend(periods, quals);
	}
	return periods;
}

static List *
or_periods(const ScopePlan *p)
{
	List	   *periods = NIL;

	foreach_ptr(Node, arm, ((BoolExpr *) p->period_or)->args)
		periods = lappend(periods, is_andclause(arm) ? ((BoolExpr *) arm)->args : list_make1(arm));
	return periods;
}

/* The interval of the time leaf the window bounds of an arm keep: the largest lower and the smallest upper bound, each a constant of the leaf's type */
static bool
arm_span(const ScopePlan *p, PeriodSpan *s)
{
	ListCell   *e;
	ListCell   *st;

	forboth(e, p->lo_exprs, st, p->lo_strats)
	{
		const Const *c = lfirst(e);
		const bool	strict = (lfirst_int(st) & ~SCOPE_BOUND_UTC_ONLY) == BTGreaterStrategyNumber;

		if (!IsA(c, Const) || c->constisnull || c->consttype != p->spec.time_type)
			return false;
		if (!s->lo.has || DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->lo.v)) > 0 ||
			(DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->lo.v)) == 0 && strict))
			s->lo = (PeriodBound) {.has = true,.strict = strict,.v = c->constvalue};
	}
	forboth(e, p->hi_exprs, st, p->hi_strats)
	{
		const Const *c = lfirst(e);
		const bool	strict = (lfirst_int(st) & ~SCOPE_BOUND_UTC_ONLY) == BTLessStrategyNumber;

		if (!IsA(c, Const) || c->constisnull || c->consttype != p->spec.time_type)
			return false;
		if (!s->hi.has || DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->hi.v)) < 0 ||
			(DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->hi.v)) == 0 && strict))
			s->hi = (PeriodBound) {.has = true,.strict = strict,.v = c->constvalue};
	}
	return true;
}

/* a ends before b begins */
static bool
before(const PeriodSpan *a, const PeriodSpan *b)
{
	int			c;

	if (!a->hi.has || !b->lo.has)
		return false;
	c = DatumGetInt32(FunctionCall2((FmgrInfo *) &a->cmp, a->hi.v, b->lo.v));
	return c < 0 || (c == 0 && (a->hi.strict || b->lo.strict));
}

/* Every time of the span is at least C (or more than C when strict) */
static bool
all_above(const PeriodSpan *s, Datum c, bool strict)
{
	const int	r = s->lo.has ? DatumGetInt32(FunctionCall2((FmgrInfo *) &s->cmp, s->lo.v, c)) : 0;

	return s->lo.has && (r > 0 || (r == 0 && (!strict || s->lo.strict)));
}

/* Every time of the span is at most C (or less than C when strict) */
static bool
all_below(const PeriodSpan *s, Datum c, bool strict)
{
	const int	r = s->hi.has ? DatumGetInt32(FunctionCall2((FmgrInfo *) &s->cmp, s->hi.v, c)) : 0;

	return s->hi.has && (r < 0 || (r == 0 && (!strict || s->hi.strict)));
}

/* The result of the CASE over the span, the same for each of its times; NULL when a test holds for some of them only */
static Const *
case_over(const ScopePlan *p, const CaseExpr *ce, const PeriodSpan *s)
{
	foreach_node(CaseWhen, w, ce->args)
	{
		const Const *c = NULL;
		const int	strat = case_test(p, (const Node *) w->expr, &c);
		const bool	up = strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber;
		const bool	holds = up ? all_above(s, c->constvalue, strat == BTGreaterStrategyNumber) : all_below(s, c->constvalue, strat == BTLessStrategyNumber);
		const bool	fails = up ? all_below(s, c->constvalue, strat == BTGreaterEqualStrategyNumber) : all_above(s, c->constvalue, strat == BTLessEqualStrategyNumber);

		if (holds)
			return (Const *) w->result;
		if (!fails)
			return NULL;
	}
	return ce->defresult != NULL ? (Const *) ce->defresult : makeNullConst(ce->casetype, -1, ce->casecollid);
}

/* The labels of a period: the constants of its VALUES row, or the result of each CASE over its arm */
static List *
period_labels(const ScopePlan *p, int at, const PeriodSpan *s)
{
	List	   *labels = NIL;

	foreach_ptr(Node, e, p->period_exprs)
	{
		Node	   *c = p->period_rel != NULL ?
			list_nth(list_nth(planner_rt_fetch(p->period_rel->relid, p->root)->values_lists, at), ((const Var *) e)->varattno - 1) :
			(Node *) case_over(p, (const CaseExpr *) e, s);

		if (c == NULL || !IsA(c, Const) || exprType(c) != exprType(e))
			return NIL;
		labels = lappend(labels, c);
	}
	return labels;
}

static bool
same_labels(const List *a, const List *b)
{
	ListCell   *x;
	ListCell   *y;

	forboth(x, a, y, b)
	{
		const Const *c = lfirst(x);
		const Const *d = lfirst(y);

		if (c->constisnull != d->constisnull || (!c->constisnull && !datum_image_eq(c->constvalue, d->constvalue, c->constbyval, c->constlen)))
			return false;
	}
	return true;
}

static bool
bound_finite(Oid time_type, Datum v)
{
	return time_type == DATEOID ? !DATE_NOT_FINITE(DatumGetDateADT(v)) :
		(time_type == TIMESTAMPOID || time_type == TIMESTAMPTZOID) && !TIMESTAMP_NOT_FINITE(DatumGetInt64(v));
}

static bool
strats_plain(const List *strats)
{
	bool		ok = true;

	foreach_int(s, strats)
		ok &= !(s & SCOPE_BOUND_UTC_ONLY);
	return ok;
}

static bool
norm_span(const PeriodSpan *in, Oid time_type, PeriodSpan *out)
{
	bool		ok = (in->lo.has || in->hi.has) &&
		(!in->lo.has || bound_finite(time_type, in->lo.v)) &&
		(!in->hi.has || bound_finite(time_type, in->hi.v));

	*out = *in;
	if (ok && time_type == DATEOID)
	{
		if (out->lo.has && out->lo.strict)
		{
			const DateADT d = DatumGetDateADT(out->lo.v);

			ok &= d < PG_INT32_MAX - 1 && IS_VALID_DATE(d + 1);
			out->lo.v = DateADTGetDatum(d + 1);
			out->lo.strict = false;
		}
		if (out->hi.has && out->hi.strict)
		{
			const DateADT d = DatumGetDateADT(out->hi.v);

			ok &= d > PG_INT32_MIN + 1 && IS_VALID_DATE(d - 1);
			out->hi.v = DateADTGetDatum(d - 1);
			out->hi.strict = false;
		}
	}
	if (ok && out->lo.has && out->hi.has)
	{
		const int	c = DatumGetInt32(FunctionCall2(&out->cmp, out->lo.v, out->hi.v));

		ok &= c < 0 || (c == 0 && !out->lo.strict && !out->hi.strict);
	}
	return ok;
}

static bool
span_contains(const PeriodSpan *outer, const PeriodSpan *inner)
{
	return (!outer->lo.has || all_above(inner, outer->lo.v, outer->lo.strict)) &&
		(!outer->hi.has || all_below(inner, outer->hi.v, outer->hi.strict));
}

/* When VALUES periods appear alongside a date OR-of-ANDs WHERE, allow skipping the OR only once every VALUES span is implied by at least one OR arm */
static bool
redundant_or_implies(ScopePlan *p, const List *vspans, Oid cmp_proc)
{
	const Oid	time_type = p->spec.time_type;
	List	   *arms = NIL;
	bool		ok = strats_plain(p->lo_strats) && strats_plain(p->hi_strats);

	foreach_ptr(List, quals, or_periods(p))
	{
		PeriodSpan	raw = {0},
					norm;

		if (!ok)
			break;
		p->lo_exprs = p->hi_exprs = p->lo_strats = p->hi_strats = NIL;
		ok &= quals != NIL;
		foreach_ptr(Expr, q, quals)
			ok &= IsA(q, OpExpr) && sift_agg_scope_compile_window_qual(p, (OpExpr *) q);
		ok &= p->spec.time_type == time_type && strats_plain(p->lo_strats) && strats_plain(p->hi_strats);
		if (ok)
		{
			fmgr_info(cmp_proc, &raw.cmp);
			ok = arm_span(p, &raw) && norm_span(&raw, time_type, &norm);
		}
		if (ok)
			arms = lappend(arms, memcpy(palloc(sizeof(norm)), &norm, sizeof(norm)));
	}
	p->spec.time_type = time_type;
	foreach_ptr(PeriodSpan, vs, vspans)
	{
		PeriodSpan	nvs;
		bool		covered = false;

		if (!ok || !norm_span(vs, time_type, &nvs))
		{
			ok = false;
			break;
		}
		foreach_ptr(PeriodSpan, arm, arms)
			if (span_contains(arm, &nvs))
			{
				covered = true;
				break;
			}
		ok &= covered;
	}
	return ok;
}

/* The windows of each period after those of the WHERE, the same strategies for every period; the arms of an OR never meet, and no two periods have the same labels */
bool
sift_agg_scope_compile_periods(ScopePlan *p)
{
	List	   *periods,
			   *lo = NIL,
			   *hi = NIL,
			   *labels = NIL,
			   *spans = NIL,
			   *first_lo = NIL,
			   *first_hi = NIL;
	List	   *shared_lo = p->lo_exprs,
			   *shared_hi = p->hi_exprs,
			   *shared_lo_strats = p->lo_strats,
			   *shared_hi_strats = p->hi_strats;
	Oid			cmp_proc = InvalidOid;

	if (p->period_rel == NULL && p->period_or == NULL)
		return true;
	if (p->leaf != NULL || p->period_exprs == NIL || p->ndim_rels > 0 || p->layout.time_col == 0)
		return false;
	periods = p->period_rel != NULL ? values_periods(p) : or_periods(p);
	if (periods == NIL || list_length(periods) > sift_limit(scope_periods, SCOPE_PERIODS_MAX))
		return false;
	foreach_ptr(List, quals, periods)
	{
		PeriodSpan *s = palloc0(sizeof(PeriodSpan));

		p->lo_exprs = p->hi_exprs = p->lo_strats = p->hi_strats = NIL;
		foreach_ptr(Expr, q, quals)
			if (!IsA(q, OpExpr) || !sift_agg_scope_compile_window_qual(p, (OpExpr *) q))
				return false;
		if (foreach_current_index(quals) == 0)
		{
			first_lo = p->lo_strats;
			first_hi = p->hi_strats;
			cmp_proc = get_opfamily_proc(sift_default_btree_opfamily(p->spec.time_type), p->spec.time_type, p->spec.time_type, BTORDER_PROC);
		}
		if (!equal(p->lo_strats, first_lo) || !equal(p->hi_strats, first_hi) || !OidIsValid(cmp_proc))
			return false;
		fmgr_info(cmp_proc, &s->cmp);
		if (p->period_or != NULL && !arm_span(p, s))
			return false;
		lo = list_concat(lo, list_concat_copy(shared_lo, p->lo_exprs));
		hi = list_concat(hi, list_concat_copy(shared_hi, p->hi_exprs));
		spans = lappend(spans, s);
		labels = lappend(labels, period_labels(p, foreach_current_index(quals), s));
		if (llast(labels) == NIL)
			return false;
	}
	for (int i = 0; i < list_length(periods); i++)
		for (int j = 0; j < i; j++)
			if (same_labels(list_nth(labels, i), list_nth(labels, j)) ||
				(p->period_rel == NULL && p->period_or != NULL && !before(list_nth(spans, i), list_nth(spans, j)) && !before(list_nth(spans, j), list_nth(spans, i))))
				return false;
	if (p->period_rel != NULL && p->period_or != NULL && !redundant_or_implies(p, spans, cmp_proc))
		return false;
	p->lo_exprs = lo;
	p->hi_exprs = hi;
	p->lo_strats = list_concat_copy(shared_lo_strats, first_lo);
	p->hi_strats = list_concat_copy(shared_hi_strats, first_hi);
	p->spec.nperiods = list_length(periods);
	p->spec.nlabels = list_length(p->period_exprs);
	p->spec.period_labels = labels;
	p->spec.grouped_const = true;
	return true;
}

/* The facts joined to the pairs and to a VALUES list by clauses of the two alone */
bool
sift_agg_scope_try_periods(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	Index		folded = sift_agg_scope_folded_semi(root, rels);
	RelOptInfo *values = NULL;
	int			rti[2],
				n = 0,
				r = -1;

	rels = bms_del_member(bms_copy(rels), folded);
	if (list_length(root->join_info_list) > 1 || sift_agg_scope_outer_join(root) || bms_num_members(rels) != 3)
		return false;
	while ((r = bms_next_member(rels, r)) >= 0)
		if (planner_rt_fetch(r, root)->rtekind == RTE_VALUES && values == NULL)
			values = root->simple_rel_array[r];
		else if (n < 2)
			rti[n++] = r;
	if (values == NULL || n != 2 || values->baserestrictinfo != NIL || values->has_eclass_joins || values->lateral_relids != NULL ||
		list_length(planner_rt_fetch(values->relid, root)->values_lists) > sift_limit(scope_periods, SCOPE_PERIODS_MAX))
		return false;
	for (int swap = 0; swap < 2; swap++)
	{
		ScopePlan	p = {.scope = scope,.root = root,.fact = root->simple_rel_array[rti[swap]],.pairs = root->simple_rel_array[rti[1 - swap]],
			.outer = sift_agg_scope_outer_join(root),.folded = folded,.period_rel = values};
		const Relids two = bms_add_member(bms_make_singleton(values->relid), rti[swap]);
		bool		joined = p.fact != NULL && p.fact->joininfo != NIL;

		if (p.fact == NULL || p.pairs == NULL || p.pairs->joininfo != NIL || !sift_agg_scope_fact_ok(root, p.fact) || !sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) ||
			p.outer)
			continue;
		foreach_node(RestrictInfo, ri, p.fact->joininfo)
			joined &= bms_is_subset(ri->required_relids, two);
		if (joined && sift_agg_scope_compile_summary_rel(&p, extra, out))
		{
			sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
			return true;
		}
	}
	return false;
}
