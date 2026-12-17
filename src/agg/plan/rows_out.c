/*
 * agg/plan/rows_out.c - the columns a row Top-N of Sift Aggregate gives (agg/topn/rows.h): the columns of the table, which the node fetches from the heap rows of the winners or the scan decodes, the columns of the
 * dimensions of a join, which the heap of the winners carries as keys the pipe fills, and the window aggregates over the whole set (count(*) OVER (), sum(x) OVER ()), which the scan folds from every
 * row it keeps into one group that every winner shows.
 */
#include "postgres.h"

#include "access/sysattr.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"

#include "agg/explain.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/rows.h"
#include "agg/topn/rows.h"
#include "bm25/planner/planner.h"

/* a window that frames the whole set: no partition, no order, and a frame from the first row to the last (or to the peers of the current row, which are all of them without an order) */
static bool
whole_set(const WindowClause *wc)
{
	const int	f = wc->frameOptions;
	const bool	to_end = (f & FRAMEOPTION_END_UNBOUNDED_FOLLOWING) != 0 || ((f & FRAMEOPTION_RANGE) != 0 && (f & FRAMEOPTION_END_CURRENT_ROW) != 0);

	return wc->partitionClause == NIL && wc->orderClause == NIL && wc->startOffset == NULL && wc->endOffset == NULL && (f & FRAMEOPTION_EXCLUSION) == 0 &&
		(f & FRAMEOPTION_START_UNBOUNDED_PRECEDING) != 0 && to_end;
}

static const WindowClause *
window_of(const Query *q, const WindowFunc *wf)
{
	foreach_node(WindowClause, wc, q->windowClause)
		if (wc->winref == wf->winref)
			return wc;
	return NULL;
}

/* the aggregate of the same name a window function over the whole set is */
static Aggref *
window_aggref(const WindowFunc *wf)
{
	Aggref	   *a = makeNode(Aggref);
	int			n = 0;

	a->aggfnoid = wf->winfnoid;
	a->aggtype = wf->wintype;
	a->aggcollid = wf->wincollid;
	a->inputcollid = wf->inputcollid;
	a->aggstar = wf->winstar;
	a->aggkind = AGGKIND_NORMAL;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggfilter = wf->aggfilter;
	a->location = wf->location;
	foreach_ptr(Expr, arg, wf->args)
	{
		a->args = lappend(a->args, makeTargetEntry(arg, ++n, NULL, false));
		a->aggargtypes = lappend_oid(a->aggargtypes, exprType((Node *) arg));
	}
	return a;
}

/* the aggregate as written: over the columns of the table, or of the join (a column of a dimension) */
static void
add_agg_desc(AggPlan *p, const Aggref *a)
{
	const Oid	relid = planner_rt_fetch(p->rel->relid, p->root)->relid;
	Aggref	   *named = (Aggref *) copyObject((const Node *) a);
	char	   *desc;

	if (!bms_is_subset(pull_varnos(p->root, (Node *) a), p->rel->relids))
		desc = sift_agg_deparse_planning(p->root, (Node *) a, true);
	else
	{
		ChangeVarNodes((Node *) named, p->rel->relid, 1, 0);
		desc = deparse_expression((Node *) named, deparse_context_for(get_rel_name(relid), relid), true, false);
	}
	p->spec.agg_desc = lappend(p->spec.agg_desc, makeString(desc));
}

static bool
total_out(AggPlan *p, const WindowFunc *wf, SiftAggRowOut *out)
{
	const WindowClause *wc = window_of(p->root->parse, wf);
	Aggref	   *a;

	if (wc == NULL || !whole_set(wc))
	{
		sift_agg_arm_refused_by(SIFT_AGG_ARM_TOPN, AGG_REFUSE_TOPN_SHAPE, "a window has PARTITION BY, ORDER BY or a frame that is not all the rows");
		return false;
	}
	if (!wf->winagg)
	{
		sift_agg_arm_refused_by(SIFT_AGG_ARM_TOPN, AGG_REFUSE_TOPN_SHAPE,
								psprintf("%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N", get_func_name(wf->winfnoid)));
		return false;
	}
	a = window_aggref(wf);
	if (!sift_agg_compile_agg_native(p, a))
	{
		sift_agg_arm_refused_by(SIFT_AGG_ARM_TOPN, AGG_REFUSE_AGGREGATE, psprintf("%s OVER () is not an aggregate the scan computes over its arguments and filter", get_func_name(wf->winfnoid)));
		return false;
	}
	add_agg_desc(p, a);
	*out = (SiftAggRowOut) {.from = SAGG_OUT_TOTAL,.at = p->spec.naggs - 1};
	return true;
}

/* Register a dimension key slot (reusing an existing one if identical) and bind the row output */
static bool
add_dim_key(AggPlan *p, SiftAggCol col, SiftAggRowFrom from, SiftAggRowOut *out)
{
	int			k;

	for (k = 0; k < p->spec.nkeys; k++)
		if (p->spec.key[k].src == col.src && p->spec.key[k].dim == col.dim && p->spec.key[k].slot == col.slot && p->spec.key[k].attno == col.attno)
			break;
	if (k == p->spec.nkeys)
	{
		if (k == SIFT_AGG_MAX_KEYS)
			return false;
		p->spec.key[p->spec.nkeys++] = col;
	}
	*out = (SiftAggRowOut) {.from = from,.at = k};
	return true;
}

/* Keep a compact 8-byte dimension row ref (ctid) for output-only wide attributes on plain base table dimensions, resolving them only for final page winners */
static bool
dim_wide_ref(AggPlan *p, const Var *v, SiftAggRowOut *out)
{
	SiftAggExt *x = p->spec.ext;
	RelOptInfo *drel = NULL;
	SiftAggXDim *xd;
	SiftAggCol	col;
	int			d = -1,
				c;

	if (x == NULL || x->ndims == 0 || v->varattno <= 0 || get_typlen(v->vartype) != -1)
		return false;
	for (int i = 0; i < x->ndims; i++)
	{
		RelOptInfo *cand = list_nth(p->dim_rels, i);

		if (cand->relid == v->varno)
		{
			d = i;
			drel = cand;
			break;
		}
	}
	if (d < 0 || drel->reloptkind != RELOPT_BASEREL || !sift_agg_in_target(drel, v) ||
		drel->cheapest_total_path == NULL || drel->cheapest_total_path->pathtype == T_IndexOnlyScan)
		return false;
	{
		const RangeTblEntry *rte = planner_rt_fetch(drel->relid, p->root);

		if (rte->rtekind != RTE_RELATION || rte->relkind != RELKIND_RELATION || rte->inh)
			return false;
	}
	xd = &x->dim[d];
	for (int j = 0; j < xd->nkeys; j++)
		if (xd->kcol[j] == v->varattno && xd->kvarno[j] == 0)
			return false;
	for (c = 0; c < xd->npay; c++)
		if (xd->pcol[c] == v->varattno && xd->pvarno[c] == 0)
			return false;
	for (c = 0; c < xd->npay && !(xd->prow_ref & (1U << c)); c++)
		;
	if (c == xd->npay)
	{
		if (c == SIFT_STAR_MAX_PAY)
			return false;
		p->dim_pexpr[d][c] = (Expr *) makeVar(drel->relid, SelfItemPointerAttributeNumber, TIDOID, -1, InvalidOid, 0);
		xd->pcol[c] = InvalidAttrNumber;
		xd->ptype[c] = INT8OID;
		xd->pvarno[c] = 0;
		xd->pres[c] = 0;
		xd->prow_ref |= 1U << c;
		xd->npay++;
	}
	col = (SiftAggCol) {.typid = INT8OID,.scale = 0,.src = SAGG_SRC_DIM,.dim = d,.slot = c};
	return add_dim_key(p, col, SAGG_OUT_DIM_HEAP, out);
}

/* a column of a dimension is a key the pipe fills for every pair (or the column of the index that probes it), which the heap of the winners carries (the one of a sort key too) */
static bool
dim_out(AggPlan *p, const Var *v, SiftAggRowOut *out)
{
	SiftAggCol	col;

	if (dim_wide_ref(p, v, out))
		return true;
	if (!sift_agg_star_column(p, (const Expr *) v, &col))
		return false;
	return add_dim_key(p, col, SAGG_OUT_KEY, out);
}

/* the key that is the column itself: a binned key reads the same column but gives its bin; nkeys for none */
static int
column_key(const AggPlan *p, const SiftAggCol *col)
{
	int			k = 0;

	while (k < p->spec.nkeys && (!sift_agg_col_same(&p->spec.key[k], col) || sift_agg_key_bin(&p->spec, k) != NULL))
		k++;
	return k;
}

/* a column of the table the scan decodes as a key the heap of winners carries (the one of a sort key too) */
static bool
store_out(AggPlan *p, const Var *v, SiftAggRowOut *out)
{
	SiftAggCol	col;
	int			k;

	if (!sift_agg_compile_sort_key(p, (Expr *) v, &col))
		return false;
	k = column_key(p, &col);
	if (k == SIFT_AGG_MAX_KEYS)
		return false;
	if (k == p->spec.nkeys)
		p->spec.key[p->spec.nkeys++] = col;
	*out = (SiftAggRowOut) {.from = SAGG_OUT_KEY,.at = k};
	return true;
}

/* a sort key of a store that reads the values of its columns as the heap holds them: the winners carry it, no heap row is fetched for it */
static bool
sort_key_out(AggPlan *p, const Var *v, SiftAggRowOut *out)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	SiftAggCol	col;
	int			k;

	if (!sift_agg_values_exact(&rel) || !sift_agg_compile_sort_key(p, (Expr *) v, &col))
		return false;
	k = column_key(p, &col);
	if (k == p->spec.nkeys)
		return false;
	*out = (SiftAggRowOut) {.from = SAGG_OUT_KEY,.at = k};
	return true;
}

static bool
score_out(AggPlan *p, const Expr *e, SiftAggRowOut *out)
{
	SiftAggCol	col;
	int			k;

	if (!sift_agg_score_col(p, e, &col))
		return false;
	k = column_key(p, &col);
	if (k == SIFT_AGG_MAX_KEYS)
		return false;
	if (k == p->spec.nkeys)
		p->spec.key[p->spec.nkeys++] = col;
	*out = (SiftAggRowOut) {.from = SAGG_OUT_KEY,.at = k};
	return true;
}

static bool
row_out(AggPlan *p, const Node *n, SiftAggRowOut *out)
{
	const Var  *v = (const Var *) n;

	if (IsA(n, WindowFunc))
		return total_out(p, (const WindowFunc *) n, out);
	if (score_out(p, (const Expr *) n, out))
		return true;
	if (!IsA(n, Var) || v->varlevelsup != 0)
		return false;
	if (v->varno != p->rel->relid)
		return dim_out(p, v, out);
	if (v->varattno <= 0 || !bms_is_empty(v->varnullingrels))
		return false;
	if (p->rows_from_store)
		return store_out(p, v, out);
	if (sort_key_out(p, v, out))
		return true;
	*out = (SiftAggRowOut) {.from = SAGG_OUT_HEAP};
	return true;
}

typedef struct RowsOutCtx
{
	AggPlan    *p;
	List	   *outs;
} RowsOutCtx;

static bool
collect_outs_walker(Node *n, RowsOutCtx *ctx)
{
	SiftAggCol	dummy;

	if (n == NULL)
		return false;
	if (IsA(n, Var) || IsA(n, WindowFunc) || IsA(n, PlaceHolderVar) || sift_agg_score_col(ctx->p, (const Expr *) n, &dummy))
	{
		ctx->outs = lappend(ctx->outs, n);
		return false;
	}
	return expression_tree_walker(n, collect_outs_walker, ctx);
}

static Node *
window_aggs_mutator(Node *n, void *context)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, WindowFunc))
		return (Node *) window_aggref((const WindowFunc *) n);
	return expression_tree_mutator(n, window_aggs_mutator, context);
}

/* the window functions of a row Top-N as the aggregates the scan gives: no WindowAgg sits above the node, and a WindowFunc has no WindowClause to be printed from */
Node *
sift_agg_rows_window_aggs(Node *expr)
{
	return window_aggs_mutator(expr, NULL);
}

bool
sift_agg_rows_outputs(AggPlan *p)
{
	RowsOutCtx	ctx = {.p = p,.outs = NIL};
	List	   *vars;

	collect_outs_walker((Node *) p->out->reltarget->exprs, &ctx);
	vars = ctx.outs;
	p->scan_tlist = NIL;
	p->spec.out = palloc(Max(list_length(vars), 1) * sizeof(SiftAggRowOut));
	foreach_ptr(Node, n, vars)
	{
		SiftAggRowOut out;
		Expr	   *entry = (Expr *) sift_agg_rows_window_aggs(n);

		if (tlist_member(entry, p->scan_tlist) != NULL)
			continue;
		if (!row_out(p, n, &out))
			return false;
		p->spec.out[p->spec.nout++] = out;
		sift_agg_tlist_add(&p->scan_tlist, entry, NULL, false);
	}
	return p->scan_tlist != NIL;
}
