/*
 * agg/scope/periods.c - the periods of a scope read: the facts joined to the rows of a VALUES list by windows of their time leaf (`JOIN (VALUES (1, s1, e1), (2, s2, e2)) p(n, s, e) ON f.t
 * BETWEEN p.s AND p.e`), or limited to an OR of windows of the time leaf whose arms do not meet (`f.t BETWEEN a AND b OR f.t BETWEEN c AND d`), grouped by labels that tell the periods apart:
 * columns of the VALUES, or a CASE of comparisons of the time leaf with constants (periods_case.c). The summary is read once a period (the window of the period and the windows of the WHERE),
 * and the tuples of a period carry its labels. A fact in two rows of the VALUES counts in both, as the join counts it; the arms of the OR count it once, as they never meet.
 */
/* check-memory: allow-allocs the periods of one statement, at most SCOPE_PERIODS_MAX */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/cost/card.h"
#include "agg/scope/ext.h"
#include "agg/scope/periods_int.h"
#include "core/limits.h"
#include "core/opclass.h"

bool
sift_agg_scope_period_values_label(const ScopePlan *p, const Node *n)
{
	return IsA(n, Var) && ((const Var *) n)->varno == p->period_rel->relid &&
		((const Var *) n)->varlevelsup == 0 && ((const Var *) n)->varattno > 0 &&
		sift_agg_scope_period_label_type_ok(((const Var *) n)->vartype, ((const Var *) n)->varcollid);
}

int
sift_agg_scope_period_col(ScopePlan *p, const Node *n)
{
	foreach_ptr(Node, e, p->period_exprs)
		if (equal(e, n))
			return SCOPE_COL_PERIOD - foreach_current_index(e);
	if (p->spec.nperiods > 0 || list_length(p->period_exprs) == SCOPE_PERIOD_LABELS_MAX ||
		!((p->period_rel != NULL && sift_agg_scope_period_values_label(p, n)) || sift_agg_scope_period_case_label(p, n)))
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
		Node	   *c = ((Var *) n)->varattno > 0 && ((Var *) n)->varattno <= list_length(v->row) ?
			list_nth(v->row, ((Var *) n)->varattno - 1) : NULL;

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

/* Resolve RTE_VALUES or pure-constant non-recursive VALUES RTE_CTE into rows of Consts; NIL if unsupported */
List *
sift_agg_scope_period_rel_rows(PlannerInfo *root, const RelOptInfo *rel)
{
	RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);

	if (rte->rtekind == RTE_VALUES)
		return !rte->lateral && rte->securityQuals == NIL && rte->values_lists != NIL && values_all_safe(rte) ? rte->values_lists : NIL;
	if (rte->rtekind == RTE_CTE && !rte->self_reference && !rte->security_barrier && !rte->lateral && rte->securityQuals == NIL)
	{
		PlannerInfo *body = sift_agg_cte_root(root, rte);
		Query	   *q = body != NULL ? body->parse : NULL;
		RangeTblRef *rtr;
		RangeTblEntry *vrte;
		List	   *rows = NIL;
		int			expected = 1,
					ncols;

		if (q == NULL || q->commandType != CMD_SELECT || q->hasAggs || q->hasWindowFuncs || q->hasTargetSRFs || q->hasDistinctOn ||
			q->hasSubLinks || q->hasModifyingCTE || q->hasRowSecurity || q->groupClause != NIL || q->groupingSets != NIL ||
			q->havingQual != NULL || q->distinctClause != NIL || q->sortClause != NIL || q->setOperations != NULL || q->limitCount != NULL ||
			q->limitOffset != NULL || q->rowMarks != NIL || q->cteList != NIL || q->jointree == NULL ||
			q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1 || !IsA(linitial(q->jointree->fromlist), RangeTblRef))
			return NIL;
		rtr = (RangeTblRef *) linitial(q->jointree->fromlist);
		vrte = rt_fetch(rtr->rtindex, q->rtable);
		if (vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL || vrte->lateral || vrte->securityQuals != NIL ||
			!values_all_safe(vrte) || contain_volatile_functions((Node *) q->targetList))
			return NIL;
		ncols = list_length(linitial(vrte->values_lists));
		foreach_node(TargetEntry, te, q->targetList)
		{
			const Node *e = sift_agg_strip_relabel((Node *) te->expr);

			if (te->resjunk || te->resno != expected++)
				return NIL;
			if (!IsA(e, Const) &&
				(!IsA(e, Var) || ((const Var *) e)->varno != rtr->rtindex ||
				 ((const Var *) e)->varlevelsup != 0 || ((const Var *) e)->varattno <= 0 ||
				 ((const Var *) e)->varattno > ncols))
				return NIL;
		}
		if (expected == 1)
			return NIL;
		foreach_ptr(List, vrow, vrte->values_lists)
		{
			List	   *out_row = NIL;

			foreach_node(TargetEntry, te, q->targetList)
			{
				const Node *e = sift_agg_strip_relabel((Node *) te->expr);

				out_row = lappend(out_row, IsA(e, Const) ? (Node *) e :
								  list_nth(vrow, ((const Var *) e)->varattno - 1));
			}
			rows = lappend(rows, out_row);
		}
		return rows;
	}
	return NIL;
}

/* The rows of the VALUES (or pure VALUES CTE), constants each: the join clauses of the facts with a row's constants in place of its columns */
static List *
values_periods(ScopePlan *p, List *rows)
{
	List	   *periods = NIL;

	if (rows == NIL)
		return NIL;
	foreach_ptr(List, row, rows)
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
		{
			if (IsA(c, Const) && c->constisnull && c->consttype == p->spec.time_type)
				s->empty = true;
			return false;
		}
		if (!s->lo.has || DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->lo.v)) > 0 ||
			(DatumGetInt32(FunctionCall2(&s->cmp, c->constvalue, s->lo.v)) == 0 && strict))
			s->lo = (PeriodBound) {.has = true,.strict = strict,.v = c->constvalue};
	}
	forboth(e, p->hi_exprs, st, p->hi_strats)
	{
		const Const *c = lfirst(e);
		const bool	strict = (lfirst_int(st) & ~SCOPE_BOUND_UTC_ONLY) == BTLessStrategyNumber;

		if (!IsA(c, Const) || c->constisnull || c->consttype != p->spec.time_type)
		{
			if (IsA(c, Const) && c->constisnull && c->consttype == p->spec.time_type)
				s->empty = true;
			return false;
		}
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

/* The labels of a period when no CASE is in period_exprs: the constants of its VALUES row */
static List *
values_row_labels(const ScopePlan *p, const List *vrow)
{
	List	   *labels = NIL;

	foreach_ptr(Node, e, p->period_exprs)
	{
		Node	   *c = list_nth(vrow, ((const Var *) e)->varattno - 1);

		if (c == NULL || !IsA(c, Const) || exprType(c) != exprType(e))
			return NIL;
		labels = lappend(labels, c);
	}
	return labels;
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
			fmgr_info(cmp_proc, &raw.cmp), ok = arm_span(p, &raw) && sift_agg_scope_norm_span(&raw, time_type, &norm) == 1;
		if (ok)
			arms = lappend(arms, memcpy(palloc(sizeof(norm)), &norm, sizeof(norm)));
	}
	p->spec.time_type = time_type;
	foreach_ptr(PeriodSpan, vs, vspans)
	{
		PeriodSpan	nvs;
		bool		covered = false;

		if (!ok || sift_agg_scope_norm_span(vs, time_type, &nvs) != 1)
		{
			ok = false;
			break;
		}
		foreach_ptr(PeriodSpan, arm, arms)
			if ((covered = span_contains(arm, &nvs)))
				break;
		ok &= covered;
	}
	return ok;
}

static void
span_bounds(Oid time_type, const PeriodSpan *s, Node **lo_out, Node **hi_out)
{
	if (s->empty)
	{
		*lo_out = (Node *) makeNullConst(time_type, -1, InvalidOid);
		*hi_out = (Node *) makeNullConst(time_type, -1, InvalidOid);
		return;
	}
	if (time_type == DATEOID)
	{
		*lo_out = (Node *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum(s->lo.has ? DatumGetDateADT(s->lo.v) : DATEVAL_NOBEGIN), false, true);
		*hi_out = (Node *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum(s->hi.has ? DatumGetDateADT(s->hi.v) : DATEVAL_NOEND), false, true);
	}
	else
	{
		*lo_out = (Node *) makeConst(time_type, -1, InvalidOid, sizeof(int64), Int64GetDatum(s->lo.has ? DatumGetInt64(s->lo.v) : DT_NOBEGIN), false, true);
		*hi_out = (Node *) makeConst(time_type, -1, InvalidOid, sizeof(int64), Int64GetDatum(s->hi.has ? DatumGetInt64(s->hi.v) : DT_NOEND), false, true);
	}
}

/* Refine each initial period span across all period_exprs (VALUES columns + multi-arm CASE / derived labels); 1 ok, 0 fail */
static int
refine_periods(const ScopePlan *p, const List *rows, const List *spans, Oid cmp_proc,
			   List **refined_spans_out, List **refined_labels_out, List **refined_rows_out)
{
	const int	max_p = sift_limit(scope_periods, SCOPE_PERIODS_MAX);
	const Oid	time_type = p->spec.time_type;
	List	   *out_spans = NIL,
			   *out_labels = NIL,
			   *out_rows = NIL;

	foreach_ptr(PeriodSpan, s0, spans)
	{
		const List *vrow = rows != NIL ? list_nth(rows, foreach_current_index(s0)) : NIL;
		PeriodSpan	norm = *s0;
		List	   *cur_spans,
				   *cur_labels = list_make1(NIL);

		if (s0->empty)
			norm.empty = true;
		else
		{
			const int	nrc = sift_agg_scope_norm_span(s0, time_type, &norm);

			if (nrc == 0)
				return 0;
			if (nrc == 2)
				norm.empty = true;
		}
		cur_spans = list_make1(memcpy(palloc(sizeof(norm)), &norm, sizeof(norm)));
		foreach_ptr(Node, e, p->period_exprs)
		{
			List	   *next_spans = NIL,
					   *next_labels = NIL;
			ListCell   *cs,
					   *cl;

			if (p->period_rel != NULL && sift_agg_scope_period_values_label(p, e))
			{
				Node	   *c = list_nth(vrow, ((const Var *) e)->varattno - 1);

				if (c == NULL || !IsA(c, Const) || exprType(c) != exprType(e))
					return 0;
				forboth(cs, cur_spans, cl, cur_labels)
				{
					next_spans = lappend(next_spans, lfirst(cs));
					next_labels = lappend(next_labels, lappend(list_copy((List *) lfirst(cl)), c));
				}
			}
			else if (sift_agg_scope_refine_case_label(p, vrow, e, time_type, cmp_proc, max_p,
													  list_length(out_spans), cur_spans, cur_labels,
													  &next_spans, &next_labels) == 0)
				return 0;
			cur_spans = next_spans;
			cur_labels = next_labels;
		}
		out_spans = list_concat(out_spans, cur_spans);
		out_labels = list_concat(out_labels, cur_labels);
		for (int k = 0; k < list_length(cur_spans); k++)
			out_rows = lappend(out_rows, unconstify(List *, vrow));
		if (list_length(out_spans) > max_p)
			return 0;
	}
	*refined_spans_out = out_spans;
	*refined_labels_out = out_labels;
	if (refined_rows_out != NULL)
		*refined_rows_out = out_rows;
	return out_spans != NIL ? 1 : 0;
}

static bool
assign_period_shifts(ScopePlan *p, const List *period_rows)
{
	if (p->period_shift_var == NULL)
		return true;
	if (p->period_rel == NULL || period_rows == NIL || list_length(period_rows) != p->spec.nperiods)
		return false;
	for (int i = 0; i < p->spec.nperiods; i++)
	{
		const List *vrow = (const List *) list_nth(period_rows, i);
		const int	att = p->period_shift_var->varattno;
		const Node *ivn = (vrow != NIL && att > 0 && att <= list_length(vrow)) ? list_nth(vrow, att - 1) : NULL;
		const Const *ivc;
		const Interval *raw;

		if (ivn == NULL || !IsA(ivn, Const))
			return false;
		ivc = (const Const *) ivn;
		if (ivc->constisnull || ivc->consttype != INTERVALOID)
			return false;
		raw = DatumGetIntervalP(ivc->constvalue);
		if (INTERVAL_NOT_FINITE(raw))
			return false;
		if (p->period_shift_neg)
		{
			if (raw->month == PG_INT32_MIN || raw->day == PG_INT32_MIN || raw->time == PG_INT64_MIN)
				return false;
			p->spec.period_shift_months[i] = -raw->month;
			p->spec.period_shift_days[i] = -raw->day;
			p->spec.period_shift_time[i] = -raw->time;
		}
		else
		{
			p->spec.period_shift_months[i] = raw->month;
			p->spec.period_shift_days[i] = raw->day;
			p->spec.period_shift_time[i] = raw->time;
		}
	}
	p->spec.has_period_shift = true;
	p->spec.month_shifted = true;
	return true;
}

/* The windows of each period after those of the WHERE, the same strategies for every period; the arms of an OR never meet, and no two periods have the same labels */
bool
sift_agg_scope_compile_periods(ScopePlan *p)
{
	List	   *rows = NIL,
			   *periods,
			   *lo = NIL,
			   *hi = NIL,
			   *labels = NIL,
			   *spans = NIL,
			   *first_lo = NIL,
			   *first_hi = NIL;
	List	   *shared_lo = p->lo_exprs,
			   *shared_hi = p->hi_exprs;
	List	   *shared_lo_strats = p->lo_strats,
			   *shared_hi_strats = p->hi_strats;
	Oid			cmp_proc = InvalidOid;
	bool		has_case = false,
				plain_period_strats = true;

	if (p->period_rel == NULL && p->period_or == NULL)
	{
		PeriodSpan	s0 = {0},
					norm = {0};

		if (p->period_shift_var != NULL)
			return false;
		if (p->period_exprs == NIL)
			return true;
		if (p->leaf != NULL || p->ndim_rels > 0 || p->layout.time_col == 0 || !OidIsValid(p->spec.time_type) ||
			(p->lo_exprs == NIL && p->hi_exprs == NIL) || !strats_plain(p->lo_strats) || !strats_plain(p->hi_strats))
			return false;
		cmp_proc = get_opfamily_proc(sift_default_btree_opfamily(p->spec.time_type), p->spec.time_type, p->spec.time_type, BTORDER_PROC);
		if (!OidIsValid(cmp_proc))
			return false;
		fmgr_info(cmp_proc, &s0.cmp);
		if (!arm_span(p, &s0) || sift_agg_scope_norm_span(&s0, p->spec.time_type, &norm) != 1)
			return false;
		spans = list_make1(memcpy(palloc(sizeof(norm)), &norm, sizeof(norm)));
		shared_lo = shared_hi = shared_lo_strats = shared_hi_strats = NIL;
		has_case = true;
		goto refine_only;
	}
	if (p->leaf != NULL || p->period_exprs == NIL || p->ndim_rels > 0 || p->layout.time_col == 0)
		return false;
	if (p->period_rel != NULL)
		rows = sift_agg_scope_period_rel_rows(p->root, p->period_rel);
	periods = p->period_rel != NULL ? values_periods(p, rows) : or_periods(p);
	if (periods == NIL || list_length(periods) > sift_limit(scope_periods, SCOPE_PERIODS_MAX))
		return false;
	foreach_ptr(Node, e, p->period_exprs)
		if (!(p->period_rel != NULL && sift_agg_scope_period_values_label(p, e)))
			has_case = true;
	foreach_ptr(List, quals, periods)
	{
		PeriodSpan *s = palloc0(sizeof(PeriodSpan));
		bool		span_ok;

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
		plain_period_strats &= strats_plain(p->lo_strats) && strats_plain(p->hi_strats);
		fmgr_info(cmp_proc, &s->cmp);
		span_ok = arm_span(p, s);
		if ((p->period_or != NULL && !span_ok) || (has_case && !span_ok && !s->empty))
			return false;
		lo = list_concat(lo, list_concat_copy(shared_lo, p->lo_exprs));
		hi = list_concat(hi, list_concat_copy(shared_hi, p->hi_exprs));
		spans = lappend(spans, s);
		if (!has_case)
		{
			labels = lappend(labels, values_row_labels(p, list_nth(rows, foreach_current_index(quals))));
			if (llast(labels) == NIL)
				return false;
		}
	}
	if (p->period_rel == NULL && p->period_or != NULL)
		for (int i = 0; i < list_length(periods); i++)
			for (int j = 0; j < i; j++)
				if (!before(list_nth(spans, i), list_nth(spans, j)) && !before(list_nth(spans, j), list_nth(spans, i)))
					return false;
	if (p->period_rel != NULL && p->period_or != NULL && !redundant_or_implies(p, spans, cmp_proc))
		return false;
refine_only:
	{
		List	   *period_rows = rows;

		if (has_case)
		{
			List	   *r_spans = NIL,
					   *r_labels = NIL,
					   *r_rows = NIL;

			if (!plain_period_strats || refine_periods(p, rows, spans, cmp_proc, &r_spans, &r_labels, &r_rows) == 0)
				return false;
			lo = hi = NIL;
			foreach_ptr(PeriodSpan, rs, r_spans)
			{
				Node	   *rlo,
						   *rhi;

				span_bounds(p->spec.time_type, rs, &rlo, &rhi);
				lo = list_concat(lo, list_concat_copy(shared_lo, list_make1(rlo)));
				hi = list_concat(hi, list_concat_copy(shared_hi, list_make1(rhi)));
			}
			first_lo = list_make1_int(BTGreaterEqualStrategyNumber);
			first_hi = list_make1_int(BTLessEqualStrategyNumber);
			labels = r_labels;
			periods = r_spans;
			period_rows = r_rows;
		}
		for (int i = 0; i < list_length(periods); i++)
			for (int j = 0; j < i; j++)
				if (sift_agg_scope_period_same_labels(list_nth(labels, i), list_nth(labels, j)))
					return false;
		p->lo_exprs = lo;
		p->hi_exprs = hi;
		p->lo_strats = list_concat_copy(shared_lo_strats, first_lo);
		p->hi_strats = list_concat_copy(shared_hi_strats, first_hi);
		p->spec.nperiods = list_length(periods);
		p->spec.nlabels = list_length(p->period_exprs);
		p->spec.period_labels = labels;
		p->spec.grouped_const = true;
		return assign_period_shifts(p, period_rows);
	}
}

/* The facts joined to the pairs and to a VALUES list (or pure VALUES CTE) by clauses of the two alone */
bool
sift_agg_scope_try_periods(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_del_member(bms_copy(bms_intersect(input_rel->relids, root->all_baserels)),
									  sift_agg_scope_folded_semi(root, bms_intersect(input_rel->relids, root->all_baserels)));
	Index		folded = sift_agg_scope_folded_semi(root, bms_intersect(input_rel->relids, root->all_baserels));
	RelOptInfo *values = NULL;
	List	   *rows = NIL;
	int			rti[2],
				n = 0,
				r = -1;

	if (list_length(root->join_info_list) > 1 || sift_agg_scope_outer_join(root) || bms_num_members(rels) != 3)
		return false;
	while ((r = bms_next_member(rels, r)) >= 0)
	{
		RelOptInfo *rel = root->simple_rel_array[r];
		List	   *rrows = rel != NULL ? sift_agg_scope_period_rel_rows(root, rel) : NIL;

		if (rrows != NIL && values == NULL)
			values = rel, rows = rrows;
		else if (n < 2)
			rti[n++] = r;
	}
	if (values == NULL || n != 2 || values->baserestrictinfo != NIL || values->has_eclass_joins || values->lateral_relids != NULL ||
		list_length(rows) > sift_limit(scope_periods, SCOPE_PERIODS_MAX))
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
