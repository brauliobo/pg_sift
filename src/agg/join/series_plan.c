/*
 * agg/join/series_plan.c - the planner of a LATERAL generate_series of the fact row (agg/join/series_plan.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"

#include "agg/ext.h"
#include "agg/join/pairs.h"
#include "agg/join/series_plan.h"
#include "agg/safety.h"

/* a bound of the series: an expression of the columns of the fact table (or of none) that PostgreSQL's evaluator computes for each row */
static bool
bound_ok(PlannerInfo *root, const RelOptInfo *fact, const Node *e)
{
	return bms_is_subset(pull_varnos(root, (Node *) e), fact->relids) && !contain_volatile_functions((Node *) e) && !expression_returns_set((Node *) e) &&
		!contain_subplans((Node *) e);
}

/* the step of the call: 1, or its third argument, a constant other than 0 */
static bool
step_of(const FuncExpr *fn, int64 *step)
{
	const Const *c = list_length(fn->args) == 3 ? (const Const *) lthird(fn->args) : NULL;

	*step = 1;
	if (c == NULL)
		return true;
	if (!IsA(c, Const) || c->constisnull)
		return false;
	*step = c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
	return *step != 0;
}

bool
sift_agg_series_rte(PlannerInfo *root, const RelOptInfo *fact, const RelOptInfo *rel, const FuncExpr **fn)
{
	const RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);
	const RangeTblFunction *rtf;
	const FuncExpr *f;
	int64		step;

	if (rel->reloptkind != RELOPT_BASEREL || rte->rtekind != RTE_FUNCTION || rte->funcordinality || list_length(rte->functions) != 1 ||
		!bms_equal(rel->lateral_relids, fact->relids))
		return false;
	rtf = linitial(rte->functions);
	f = (const FuncExpr *) rtf->funcexpr;
	if (!IsA(f, FuncExpr) || (f->funcid != F_GENERATE_SERIES_INT4_INT4 && f->funcid != F_GENERATE_SERIES_INT4_INT4_INT4 && f->funcid != F_GENERATE_SERIES_INT8_INT8 &&
							  f->funcid != F_GENERATE_SERIES_INT8_INT8_INT8) ||
		!bound_ok(root, fact, linitial(f->args)) || !bound_ok(root, fact, lsecond(f->args)) || !step_of(f, &step))
		return false;
	*fn = f;
	return true;
}

/* a bound as an expression of the columns of the pairs, each of a type the evaluator of the pipe takes: 1 + its place in the keys the pipe computes; 0 when it cannot be */
static int
bound_expr(AggPlan *p, const Node *bound)
{
	Node	   *e = sift_agg_pair_expr(p, (Node *) bound);

	if (e == NULL)
		return 0;
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS))
		if (sift_agg_class(p->xseed->rcol[v->varattno - 1].typid) == SAGG_C_NONE)
			return 0;
	p->xseed->kexpr = lappend(p->xseed->kexpr, e);
	p->kexpr_raises |= p->root != NULL ? agg_planned_expr_may_raise(p->root, unconstify(Node *, bound)) : agg_node_may_raise((Node *) e);
	return list_length(p->xseed->kexpr);
}

bool
sift_agg_series_seed(AggPlan *p, RelOptInfo *rel, const FuncExpr *fn, bool left)
{
	SiftAggXSeries *s;

	if (p->xseed == NULL)
		p->xseed = sift_agg_ext_new();
	s = &p->xseed->series;
	s->type = fn->funcresulttype;
	s->left = left;
	p->series_rel = rel;
	return step_of(fn, &s->step) && (s->lo = bound_expr(p, linitial(fn->args))) > 0 && (s->hi = bound_expr(p, lsecond(fn->args))) > 0;
}

bool
sift_agg_series_column(const AggPlan *p, const Var *v, SiftAggCol *out)
{
	if (p->series_rel == NULL || v->varno != p->series_rel->relid || v->varlevelsup != 0 || v->varattno != 1)
		return false;
	*out = (SiftAggCol) {.typid = v->vartype,.src = SAGG_SRC_DIM,.dim = SIFT_AGG_SERIES_DIM,.slot = 0};
	return true;
}

bool
sift_agg_series_quals(SiftAggJoinShape *sh)
{
	if (sh->elem_left && sh->elem->baserestrictinfo != NIL)
		return false;
	sh->resid = list_concat_unique_ptr(sh->resid, sh->elem->baserestrictinfo);
	return true;
}

Cost
sift_agg_series_cost(double pairs)
{
	return pairs * cpu_operator_cost * 2.0;
}
