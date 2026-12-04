/*
 * agg/cost/card.c - the clauses of a relation as the predicates of agg/cost/card_est.h, and the rows and groups the statistics of the index give for them.
 */
#include "postgres.h"

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/jsonpath.h"
#include "agg/safety.h"
#include "agg/engine.h"
#include "agg/cost/card.h"
#include "agg/qual/step.h"
#include "agg/vexpr.h"

/* the integer a Const stands for in the order of its leaf: int2, int4, int8, date, timestamp, timestamptz; false for any other type */
static bool
leaf_value(Oid typid, Datum d, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
		case DATEOID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			*out = DatumGetInt64(d);
			return true;
		default:
			return false;
	}
}

int
sift_agg_card_leaf(const IndexOptInfo *ix, int col)
{
	SIFT_INVARIANT(col < ix->ncolumns, "column %d of an index of %d columns", col, ix->ncolumns);
	return sift_agg_rel_card_leaf(ix->indexoid, col);
}

static int
leaf_of(const IndexOptInfo *ix, Index relid, const Node *e)
{
	const Var  *v = (const Var *) e;
	SiftAggClass cls;

	if (e == NULL || !IsA(e, Var) || v->varno != relid || v->varlevelsup != 0)
		return -1;
	cls = sift_agg_class(v->vartype);
	return (cls == SAGG_C_I32 || cls == SAGG_C_I64) && v->vartype != NUMERICOID && agg_index_col(ix, v->varattno) >= 0 ? sift_agg_card_leaf(ix, agg_index_col(ix, v->varattno)) : -1;
}

static SiftCardPred *
pred_add(SiftAggCardQuery *o, SiftCardPredKind kind, int leaf)
{
	SiftCardPred *p;

	if (o->q.npreds == SIFT_CARD_MAX_PREDS)
		return NULL;
	p = &o->preds[o->q.npreds++];
	*p = (SiftCardPred) {.kind = kind,.col = (uint16) leaf};
	return p;
}

static void
range_add(SiftAggCardQuery *o, int leaf, bool is_lo, int64 bound)
{
	SiftCardPred *p = NULL;

	for (uint32 i = 0; i < o->q.npreds && p == NULL; i++)
		if (o->preds[i].kind == SCP_RANGE && o->preds[i].col == leaf)
			p = &o->preds[i];
	if (p == NULL && (p = pred_add(o, SCP_RANGE, leaf)) == NULL)
		return;
	if (is_lo)
	{
		p->lo = p->has_lo ? Max(p->lo, bound) : bound;
		p->has_lo = true;
	}
	else
	{
		p->hi = p->has_hi ? Min(p->hi, bound) : bound;
		p->has_hi = true;
	}
}

static bool
compare_pred(SiftAggCardQuery *o, const char *name, int leaf, int64 c, bool flipped)
{
	SiftCardPred *p;
	const char *op = name;

	if (flipped)
		op = name[0] == '<' ? (name[1] == '=' ? ">=" : ">") : name[0] == '>' ? (name[1] == '=' ? "<=" : "<") : name;
	if (strcmp(op, "=") == 0)
	{
		if ((p = pred_add(o, SCP_EQ, leaf)) == NULL)
			return false;
		o->vals[o->nvals] = (uint64) c;
		p->vals = &o->vals[o->nvals++];
		p->nvals = 1;
		return true;
	}
	if (strcmp(op, "<") == 0 && c > INT64_MIN)
		range_add(o, leaf, false, c - 1);
	else if (strcmp(op, "<=") == 0)
		range_add(o, leaf, false, c);
	else if (strcmp(op, ">") == 0 && c < INT64_MAX)
		range_add(o, leaf, true, c + 1);
	else if (strcmp(op, ">=") == 0)
		range_add(o, leaf, true, c);
	else
		return false;
	return true;
}

static bool
op_pred(SiftAggCardQuery *o, const OpExpr *op, Index relid, const IndexOptInfo *ix)
{
	const Node *l,
			   *r;
	const char *name;
	int			leaf;
	int64		c;
	bool		flipped;

	if (list_length(op->args) != 2 || get_func_namespace(get_opcode(op->opno)) != PG_CATALOG_NAMESPACE || (name = get_opname(op->opno)) == NULL)
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	flipped = IsA(r, Var);
	if (flipped)
	{
		const Node *t = l;

		l = r;
		r = t;
	}
	if ((leaf = leaf_of(ix, relid, l)) < 0 || !IsA(r, Const) || ((Const *) r)->constisnull || !leaf_value(((Const *) r)->consttype, ((Const *) r)->constvalue, &c))
		return false;
	return compare_pred(o, name, leaf, c, flipped);
}

/* col = ANY($1): the one clause with a parameter the estimator takes, as a list of a length it does not know; every other use of a parameter has no value at plan time */
static bool
is_param_list(const Node *e)
{
	return IsA(e, ScalarArrayOpExpr) && IsA(lsecond(((ScalarArrayOpExpr *) e)->args), Param) && !agg_node_has_extern_param(linitial(((ScalarArrayOpExpr *) e)->args));
}

static bool
in_pred(SiftAggCardQuery *o, const ScalarArrayOpExpr *sa, Index relid, const IndexOptInfo *ix)
{
	const Node *arr;
	const char *name;
	SiftCardPred *p;
	int			leaf;

	if (!sa->useOr || list_length(sa->args) != 2 || (leaf = leaf_of(ix, relid, linitial(sa->args))) < 0 || (name = get_opname(sa->opno)) == NULL || strcmp(name, "=") != 0)
		return false;
	arr = lsecond(sa->args);
	if (IsA(arr, Param) && ((Param *) arr)->paramkind == PARAM_EXTERN)
	{
		if ((p = pred_add(o, SCP_IN, leaf)) != NULL)
			p->unknown_len = true;
		return p != NULL;
	}
	if (IsA(arr, Const) && !((Const *) arr)->constisnull)
	{
		const Datum raw = ((Const *) arr)->constvalue;
		ArrayType  *a = DatumGetArrayTypeP(raw);
		Datum	   *elems;
		bool	   *nulls;
		int			n;
		const uint32 first = o->nvals;
		int64		c;
		bool		ok = false;

		if (ARR_NDIM(a) <= 1 && (uint64) o->nvals + ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a)) <= o->cap &&
			(p = pred_add(o, SCP_IN, leaf)) != NULL)
		{
			sift_agg_array_elems(a, &elems, &nulls, &n);
			for (int i = 0; i < n; i++)
				if (!nulls[i] && leaf_value(ARR_ELEMTYPE(a), elems[i], &c))
					o->vals[o->nvals++] = (uint64) c;
			pfree(elems);
			pfree(nulls);
			p->vals = &o->vals[first];
			p->nvals = o->nvals - first;
			ok = true;
		}
		if ((Pointer) a != DatumGetPointer(raw))
			pfree(a);
		return ok;
	}
	return false;
}

static bool
null_pred(SiftAggCardQuery *o, const NullTest *nt, Index relid, const IndexOptInfo *ix)
{
	const int	leaf = nt->argisrow ? -1 : leaf_of(ix, relid, (Node *) nt->arg);

	return leaf >= 0 && pred_add(o, nt->nulltesttype == IS_NULL ? SCP_IS_NULL : SCP_IS_NOT_NULL, leaf) != NULL;
}

uint32
sift_agg_const_array_len(const Node *e)
{
	Datum		raw;
	ArrayType  *a;
	uint32		n;

	if (e == NULL || !IsA(e, Const) || ((Const *) e)->constisnull)
		return 0;
	raw = ((Const *) e)->constvalue;
	a = DatumGetArrayTypeP(raw);
	n = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
	if ((Pointer) a != DatumGetPointer(raw))
		pfree(a);
	return n;
}

/* every equality and every constant list of the clauses fit one array of values: a list holds at most the elements of its array, and the array of values at most what one allocation holds (a list that does not fit is left to the executor) */
static uint32
values_bound(const List *clauses)
{
	uint64		n = list_length(clauses);

	foreach_ptr(RestrictInfo, ri, (List *) clauses)
		if (IsA(ri->clause, ScalarArrayOpExpr))
			n += sift_agg_const_array_len(lsecond(((ScalarArrayOpExpr *) ri->clause)->args));
	return (uint32) Min(n, MaxAllocSize / sizeof(uint64));
}

void
sift_agg_card_query(const List *clauses, Index relid, const IndexOptInfo *ix, SiftAggCardQuery *out)
{
	*out = (SiftAggCardQuery) {0};
	out->cap = values_bound(clauses);
	out->vals = palloc(Max(out->cap, 1) * sizeof(uint64));
	foreach_ptr(RestrictInfo, ri, (List *) clauses)
	{
		const Node *e = (Node *) ri->clause;
		bool		taken;

		if (agg_node_has_extern_param(e) && !is_param_list(e))
		{
			out->rest = lappend(out->rest, ri);
			continue;
		}
		switch (nodeTag(e))
		{
			case T_OpExpr:
				taken = op_pred(out, (OpExpr *) e, relid, ix);
				if (taken && out->q.npreds > 0 && out->preds[out->q.npreds - 1].kind == SCP_EQ)
					out->eq[out->q.npreds - 1] = (OpExpr *) e;
				break;
			case T_ScalarArrayOpExpr:
				taken = in_pred(out, (ScalarArrayOpExpr *) e, relid, ix);
				break;
			case T_NullTest:
				taken = null_pred(out, (NullTest *) e, relid, ix);
				break;
			default:
				taken = false;
		}
		if (!taken)
			out->rest = lappend(out->rest, ri);
	}
	out->q = (SiftCardQuery) {.preds = out->preds,.npreds = out->q.npreds,.lead_col = -1,.has_uncovered = out->rest != NIL};
}

static bool
may_leak(PlannerInfo *root, RelOptInfo *rel)
{
	return root->parse->hasRowSecurity || agg_rte_has_rls(root, planner_rt_fetch(rel->relid, root));
}

/* the constant c of the equality op is among the common values of the statistics of vd: a count of it in a sample of the rows */
static bool
mcv_has(VariableStatData *vd, const OpExpr *op, const Const *c, bool varonleft)
{
	AttStatsSlot sslot;
	FmgrInfo	eq;
	bool		found = false;

	if (HeapTupleIsValid(vd->statsTuple) && get_attstatsslot(&sslot, vd->statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_VALUES))
	{
		fmgr_info(get_opcode(op->opno), &eq);
		for (int i = 0; i < sslot.nvalues && !found; i++)
			found = DatumGetBool(FunctionCall2Coll(&eq, op->inputcollid, varonleft ? sslot.values[i] : c->constvalue, varonleft ? c->constvalue : sslot.values[i]));
		free_attstatsslot(&sslot);
	}
	return found;
}

/* the constant of an equality of rel is among the common values of PostgreSQL's statistics of its column */
static bool
pg_common(PlannerInfo *root, const RelOptInfo *rel, const OpExpr *op)
{
	VariableStatData vd;
	Node	   *other;
	bool		varonleft,
				common = false;

	if (get_restriction_variable(root, op->args, rel->relid, &vd, &other, &varonleft))
	{
		common = IsA(other, Const) && mcv_has(&vd, op, (const Const *) other, varonleft);
		ReleaseVariableStats(vd);
	}
	return common;
}

/* an equality the sampled zones only share out among the values of their ranges, of a value PostgreSQL counted: its estimate stands */
static bool
pg_counted(PlannerInfo *root, const RelOptInfo *rel, const SiftAggCardQuery *cq, const SiftCardEst *est)
{
	bool		counted = false;

	for (uint32 i = 0; i < cq->q.npreds && !counted; i++)
		counted = est->shared[i] && cq->eq[i] != NULL && pg_common(root, rel, cq->eq[i]);
	return counted;
}

bool
sift_agg_card_rel(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view)
{
	SiftAggCardQuery cq;
	SiftCardEst est;
	double		rest_sel = 1.0;

	if (view == NULL || view->rows_from_pg || may_leak(root, rel))
		return false;
	sift_agg_card_query(ix != NULL && ix->indpred != NIL && ix->predOK ? ix->indrestrictinfo : rel->baserestrictinfo, rel->relid, ix, &cq);
	sift_card_estimate(view, &cq.q, &est);
	if (est.confidence < SIFT_AGG_CARD_TRUST || pg_counted(root, rel, &cq, &est))
	{
		pfree(cq.vals);
		list_free(cq.rest);
		return false;
	}
	if (cq.rest != NIL)
		rest_sel = clauselist_selectivity(root, cq.rest, 0, JOIN_INNER, NULL);
	rel->rows = clamp_row_est(est.est_rows * rest_sel);
	pfree(cq.vals);
	list_free(cq.rest);
	return true;
}

double
sift_agg_card_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, List *clauses, List **rest)
{
	SiftAggCardQuery cq;
	SiftCardEst est;

	if (view == NULL || view->n_sample == 0 || may_leak(root, rel))
	{
		*rest = clauses;
		return -1;
	}
	sift_agg_card_query(clauses, rel->relid, ix, &cq);
	sift_card_estimate(view, &cq.q, &est);
	pfree(cq.vals);
	*rest = cq.rest;
	return est.g_total > 0 ? est.g_eff / est.g_total : -1;
}

double *
sift_agg_card_undecided(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view)
{
	SiftAggCardQuery cq;
	SiftCardEst est;
	double	   *keep;
	uint32		n;
	List	   *actual,
			   *vars;

	if (view == NULL || view->n_sample == 0 || may_leak(root, rel))
		return NULL;
	sift_agg_card_query(rel->baserestrictinfo, rel->relid, ix, &cq);
	sift_card_estimate(view, &cq.q, &est);
	n = Min(cq.q.npreds, SIFT_CARD_MAX_PREDS);
	keep = palloc(view->ncols * sizeof(double));
	for (uint32 l = 0; l < view->ncols; l++)
		keep[l] = 1.0;
	for (uint32 i = 0; i < n; i++)
		if (cq.q.preds[i].col < view->ncols)
			keep[cq.q.preds[i].col] = 0;
	for (uint32 i = 0; i < n; i++)
		if (cq.q.preds[i].col < view->ncols)
			keep[cq.q.preds[i].col] = Max(keep[cq.q.preds[i].col], 1.0 - est.decided[i]);
	actual = extract_actual_clauses(cq.rest, false);
	vars = pull_var_clause((Node *) actual, PVC_RECURSE_PLACEHOLDERS);
	foreach_node(Var, v, vars)
	{
		const int	leaf = leaf_of(ix, rel->relid, (Node *) v);

		if (leaf >= 0 && (uint32) leaf < view->ncols)
			keep[leaf] = 1.0;
	}
	list_free(vars);
	list_free(actual);
	pfree(cq.vals);
	list_free(cq.rest);
	return keep;
}

/* the share of the rows of the table that the quals of the table on the column of v alone keep */
static double
own_quals_sel(PlannerInfo *root, RelOptInfo *rel, const Var *v)
{
	List	   *own = NIL;
	double		sel;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		List	   *vars = pull_var_clause((Node *) ri->clause, PVC_RECURSE_PLACEHOLDERS);

		if (list_length(vars) == 1 && ((Var *) linitial(vars))->varattno == v->varattno)
			own = lappend(own, ri);
		list_free(vars);
	}
	sel = clauselist_selectivity(root, own, 0, JOIN_INNER, NULL);
	list_free(own);
	return sel;
}

/* the microseconds a date or timestamp column spans from lo to hi under the quals of the table on it alone, its rows taken as spread over the span */
static double
span_us(PlannerInfo *root, RelOptInfo *rel, const Var *v, int64 lo, int64 hi)
{
	const double span = (double) hi - (double) lo;

	return (v->vartype == DATEOID ? (span + 1) * USECS_PER_DAY : span) * own_quals_sel(root, rel, v);
}

/* the distinct values of a leaf that the predicates on it leave: the constants of an equality or a list, the share of its range that a range keeps */
static double
leaf_values(const SiftCardQuery *q, const SiftColCardStats *cs, int leaf)
{
	const double span = (double) cs->max_i64 - (double) cs->min_i64 + 1.0;
	double		nd = cs->ndv_est;

	for (uint32 i = 0; i < q->npreds; i++)
	{
		const SiftCardPred *p = &q->preds[i];

		if (p->col != leaf)
			continue;
		if ((p->kind == SCP_EQ || p->kind == SCP_IN) && !p->unknown_len)
			nd = Min(nd, (double) p->nvals);
		else if (p->kind == SCP_RANGE && (cs->flags & SIFT_CSTAT_HAS_RANGE))
		{
			const double lo = p->has_lo ? Max((double) p->lo, (double) cs->min_i64) : (double) cs->min_i64,
						hi = p->has_hi ? Min((double) p->hi, (double) cs->max_i64) : (double) cs->max_i64;

			nd *= Max(hi - lo + 1.0, 0.0) / span;
		}
	}
	return nd;
}

/* a value of a date or timestamp column is -infinity or infinity: a range that ends at one has no span that counts calendar units */
static bool
value_infinite(const Var *v, int64 x)
{
	return v->vartype == DATEOID ? DATE_NOT_FINITE((DateADT) x) : TIMESTAMP_NOT_FINITE(x);
}

/* the calendar units e counts over the span lo..hi of its column, at most ndv (< 0: unknown); -1: an end of the span is infinite */
static double
span_groups(PlannerInfo *root, RelOptInfo *rel, const Var *v, const Node *e, int64 lo, int64 hi, double ndv)
{
	double		n;

	if (value_infinite(v, lo) || value_infinite(v, hi) || (n = sift_agg_calendar_values(e, span_us(root, rel, v, lo, hi))) <= 0)
		return -1;
	return ndv >= 0 ? Min(n, Max(ndv, 1.0)) : n;
}

/* the span of the values the statistics of PostgreSQL hold for the column of v (its most common values and its histogram), and the distinct values they count */
static double
stats_groups(PlannerInfo *root, RelOptInfo *rel, const Var *v, const Node *e)
{
	VariableStatData vd;
	AttStatsSlot slot;
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;
	bool		isdefault;
	double		ndv;

	examine_variable(root, (Node *) v, 0, &vd);
	for (int kind = STATISTIC_KIND_MCV; kind <= STATISTIC_KIND_HISTOGRAM; kind++)
		if (HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&slot, vd.statsTuple, kind, InvalidOid, ATTSTATSSLOT_VALUES))
		{
			for (int i = 0; i < slot.nvalues; i++)
			{
				const int64 x = v->vartype == DATEOID ? DatumGetDateADT(slot.values[i]) : DatumGetInt64(slot.values[i]);

				lo = Min(lo, x);
				hi = Max(hi, x);
			}
			free_attstatsslot(&slot);
		}
	ndv = get_variable_numdistinct(&vd, &isdefault);
	ReleaseVariableStats(vd);
	return lo > hi ? -1 : span_groups(root, rel, v, e, lo, hi, isdefault ? -1 : ndv);
}

/*
 * the groups of a calendar key of one date or timestamp column (date_trunc, extract): the units its span holds, where PostgreSQL counts the column's values; the span of its leaf in view,
 * else of the statistics of PostgreSQL (a table, a column the view has no range of); -1: no such key
 */
static double
calendar_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const Node *e)
{
	List	   *vars = pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS);
	const Var  *v = list_length(vars) == 1 ? linitial(vars) : NULL;
	const int	leaf = view != NULL && v != NULL ? leaf_of(ix, rel->relid, (Node *) v) : -1;
	const SiftColCardStats *cs = leaf >= 0 ? sift_card_col(view, (uint32) leaf) : NULL;

	list_free(vars);
	if (v == NULL || (v->vartype != DATEOID && v->vartype != TIMESTAMPOID && v->vartype != TIMESTAMPTZOID))
		return -1;
	if (cs == NULL || !(cs->flags & SIFT_CSTAT_HAS_RANGE))
		return stats_groups(root, rel, v, e);
	return span_groups(root, rel, v, e, cs->min_i64, cs->max_i64, cs->flags & SIFT_CSTAT_HAS_NDV ? cs->ndv_est : -1);
}

/* the distinct values of an integer leaf over rows; -1: its statistics have none */
static double
leaf_groups(const SiftCardStatsView *view, int leaf, double rows)
{
	if (leaf < 0 || (uint32) leaf >= view->ncols || !(view->cols[leaf].flags & SIFT_CSTAT_HAS_NDV))
		return -1;
	return sift_card_ndv(view->cols[leaf].ndv_est, Max((double) view->total_live_rows, 1.0), rows);
}

/* the groups of an integer leaf modulo a constant c (id % 4): at most |c| remainders of a leaf with no negative value, 2|c| - 1 otherwise, and no more than the leaf's values; -1: no such key */
static double
modulo_groups(const RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const Node *e, double rows)
{
	const OpExpr *op = IsA(e, OpExpr) ? (const OpExpr *) e : NULL;
	const Const *c = op != NULL && list_length(op->args) == 2 && IsA(lsecond(op->args), Const) ? lsecond_node(Const, op->args) : NULL;
	const int	leaf = c != NULL && !c->constisnull ? leaf_of(ix, rel->relid, linitial(op->args)) : -1;
	const SiftColCardStats *cs = leaf >= 0 ? sift_card_col(view, (uint32) leaf) : NULL;
	const double values = leaf >= 0 ? leaf_groups(view, leaf, rows) : -1;
	int64		m;

	if (cs == NULL || (op->opfuncid != F_INT2MOD && op->opfuncid != F_INT4MOD && op->opfuncid != F_INT8MOD) || !leaf_value(c->consttype, c->constvalue, &m) || m == 0)
		return -1;
	return Min(values >= 0 ? values : rows, (cs->flags & SIFT_CSTAT_HAS_RANGE) && cs->min_i64 >= 0 ? fabs((double) m) : 2.0 * fabs((double) m) - 1);
}

/* the groups of one key over rows: the distinct values of its leaf that the predicates q of the table leave, over the rows its quals keep, the units of a calendar key,
 * or the remainders of a modulo; -1: unknown */
static double
key_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const SiftCardQuery *q, const Node *e, double rows)
{
	const int	leaf = view != NULL ? leaf_of(ix, rel->relid, e) : -1;
	const SiftColCardStats *cs = leaf >= 0 ? sift_card_col(view, (uint32) leaf) : NULL;
	double		g;

	if (leaf >= 0)
		return cs != NULL && (cs->flags & SIFT_CSTAT_HAS_NDV) ?
			sift_card_ndv(leaf_values(q, cs, leaf), Max((double) view->total_live_rows * own_quals_sel(root, rel, (const Var *) e), 1.0), rows) : -1;
	if ((g = calendar_groups(root, rel, ix, view, e)) > 0)
		return Min(g, rows);
	return view != NULL ? modulo_groups(rel, ix, view, e, rows) : -1;
}

/*
 * the groups of keys some of which the statistics of the index do not count (d[i] < 0): PostgreSQL's count of each of those, combined with the others, and never more than PostgreSQL's
 * count of all of them, which knows a key computed from columns of the other keys adds no group (wk + 1 beside wk) and reads the extended statistics of the table
 */
static double
mixed_groups(PlannerInfo *root, const List *group_exprs, double *d, double rows)
{
	double		all;
	double		multi;

	for (int i = 0; i < list_length(group_exprs); i++)
		if (d[i] < 0)
		{
			List	   *one = list_make1(list_nth(group_exprs, i));

			d[i] = estimate_num_groups(root, one, rows, NULL, NULL);
			list_free(one);
		}
	all = estimate_num_groups(root, (List *) group_exprs, rows, NULL, NULL);
	multi = sift_card_ndv_multi(d, list_length(group_exprs), rows, 0);
	return Min(multi, all);
}

double
sift_agg_card_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const List *group_exprs, double rows)
{
	double		d[SIFT_CARD_MAX_PREDS];
	int			n = 0,
				known = 0;
	SiftAggCardQuery cq = {0};

	if (may_leak(root, rel) || list_length(group_exprs) > SIFT_CARD_MAX_PREDS)
		return -1;
	if (view != NULL)
		sift_agg_card_query(rel->baserestrictinfo, rel->relid, ix, &cq);
	foreach_ptr(Node, e, (List *) group_exprs)
	{
		d[n] = key_groups(root, rel, ix, view, &cq.q, strip_relabel(e), rows);
		known += d[n++] >= 0;
	}
	if (cq.vals != NULL)
		pfree(cq.vals);
	list_free(cq.rest);
	if (n > 0 && known == 0)
		return -1;
	return known < n ? mixed_groups(root, group_exprs, d, rows) : n == 0 ? 1.0 : sift_card_ndv_multi(d, n, rows, 0);
}
