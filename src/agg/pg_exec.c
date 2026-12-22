/*
 * agg/pg_exec.c - the expressions of a spec that the node prepares when it begins (agg/pg_exec.h).
 */
#include "postgres.h"

#include "agg/ext.h"
#include "agg/pg_exec.h"
#include "agg/pipe.h"
#include "agg/qual/pg.h"

static bool
item_exec(Node *item)
{
	return sift_agg_pgexpr_exec(linitial(castNode(List, item)));
}

void
sift_agg_exec_begin(SiftAggSpec *spec, PlanState *ps)
{
	MemoryContext cx = ps->state->es_query_cxt;
	SiftAggExec *x = MemoryContextAllocZero(cx, sizeof(SiftAggExec));
	const int	nitems = list_length(spec->pgexpr);
	MemoryContext old = MemoryContextSwitchTo(cx);
	List	   *uncast = sift_agg_bq_uncast(spec->vqual);

	x->ps = ps;
	x->qual = sift_agg_pgqual_prepare(cx, ps, spec->vqual, spec->vqual_ordered);
	x->qual_uncast = sift_agg_pgqual_prepare(cx, ps, uncast, spec->vqual_ordered);
	list_free(uncast);
	x->heap_qual = spec->ext != NULL ? ExecInitQual(spec->ext->heap_where, ps) : NULL;
	MemoryContextSwitchTo(old);
	x->item = MemoryContextAllocZero(cx, Max(nitems, 1) * sizeof(SiftAggPgExpr *));
	for (int i = 0; i < nitems; i++)
		if (item_exec(list_nth(spec->pgexpr, i)))
		{
			SiftAggPgItem it;
			SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];

			sift_agg_pgexpr_item_at(spec, i, &it);
			for (int c = 0; c < it.nin; c++)
				pin[c] = (SiftAggPgIn) {.typid = it.col[c].typid,.scale = it.col[c].scale};
			x->item[i] = sift_agg_pgexpr_open(cx, ps, it.expr, it.nin, pin);
			x->item[i]->restype = it.restype;
		}
	if (spec->ext != NULL)
		foreach_ptr(Expr, e, spec->ext->jexpr)
			if (sift_agg_pgexpr_exec((Node *) e))
			{
				if (x->joined == NULL)
					x->joined = MemoryContextAllocZero(cx, list_length(spec->ext->jexpr) * sizeof(SiftAggKeyExpr *));
				x->joined[foreach_current_index(e)] = sift_agg_key_expr_new(cx, ps, spec->ext, e);
			}
	spec->exec = x;
}

void
sift_agg_exec_reset(const SiftAggSpec *spec)
{
	const SiftAggExec *x = spec != NULL ? spec->exec : NULL;

	if (x == NULL)
		return;
	sift_agg_pgexpr_reset_cache(x->qual);
	sift_agg_pgexpr_reset_cache(x->qual_uncast);
	for (int i = 0; i < list_length(spec->pgexpr); i++)
		sift_agg_pgexpr_reset_cache(x->item[i]);
	if (x->joined != NULL && spec->ext != NULL)
		for (int j = 0; j < list_length(spec->ext->jexpr); j++)
			sift_agg_key_expr_reset(x->joined[j]);
	if (x->map_joined != NULL && spec->ext != NULL)
		for (int j = 0; j < list_length(spec->ext->jexpr); j++)
			sift_agg_pgexpr_reset_cache(x->map_joined[j]);
	if (x->map_resid != NULL && spec->ext != NULL)
		for (int j = 0; j < list_length(spec->ext->resid); j++)
			sift_agg_pgexpr_reset_cache(x->map_resid[j]);
}

ExprContext *
sift_agg_exec_context(const SiftAggSpec *spec)
{
	return CreateExprContext(spec->exec->ps->state);
}

void
sift_agg_exec_rebind_vqual(SiftAggSpec *spec, MemoryContext cx)
{
	SiftAggExec *x;
	MemoryContext old;
	List	   *uncast;

	if (spec->exec == NULL)
		return;
	x = MemoryContextAlloc(cx, sizeof(SiftAggExec));
	*x = *spec->exec;
	old = MemoryContextSwitchTo(cx);
	uncast = sift_agg_bq_uncast(spec->vqual);
	x->qual = sift_agg_pgqual_prepare(cx, x->ps, spec->vqual, spec->vqual_ordered);
	x->qual_uncast = sift_agg_pgqual_prepare(cx, x->ps, uncast, spec->vqual_ordered);
	list_free(uncast);
	MemoryContextSwitchTo(old);
	spec->exec = x;
}
