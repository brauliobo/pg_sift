/*
 * agg/group/derive.c - the derived keys and arguments of a batch (SiftAggSpec.derive) for the groups of Sift Aggregate. An argument that only aggregates with a FILTER (WHERE ..) read is computed for the
 * rows the clauses of those aggregates keep, as PostgreSQL computes it: a row the FILTER leaves out never raises the error of its argument (sum(id / g) FILTER (WHERE g <> 0)). The columns the
 * clauses, the keys or an aggregate with no FILTER read are computed first, for every active row, so that the clauses can be evaluated.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"

#include "agg/group/int.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"

static void
mark_open(bool *open, const SiftAggCol *c)
{
	if (c->derive > 0)
		open[c->derive - 1] = true;
}

static void
mark_clause(SiftAggGroup *g, const SiftAggCol *c, int fclause)
{
	if (c->derive > 0)
		g->dclause[c->derive - 1] |= UINT64CONST(1) << (fclause - 1);
}

/* dclause[k]: the clauses whose rows the derived column k is computed for, 0 when every active row needs it (a key, a column of a clause, a prefix of another derivation or an aggregate with no FILTER reads it) */
void
group_derive_init(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	bool		open[SIFT_AGG_MAX_DERIVE] = {false};

	for (int i = 0; i < spec->nkeys; i++)
		mark_open(open, &spec->key[i]);
	for (int i = 0; i < spec->nfcols; i++)
		mark_open(open, &spec->fcol[i]);
	for (int k = 0; k < spec->nderive; k++)
		for (int j = 0; j < k; j++)
			open[j] |= sift_vn_prefix_of(&spec->derive[j], &spec->derive[k]);
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->fclause == 0)
		{
			mark_open(open, &a->arg);
			mark_open(open, &a->arg2);
			for (int i = 0; i < a->nxcols; i++)
				mark_open(open, &a->xcol[i]);
			continue;
		}
		mark_clause(g, &a->arg, a->fclause);
		mark_clause(g, &a->arg2, a->fclause);
		for (int i = 0; i < a->nxcols; i++)
			mark_clause(g, &a->xcol[i], a->fclause);
	}
	for (int k = 0; k < spec->nderive; k++)
		if (open[k])
			g->dclause[k] = 0;
}

/* the active rows of bs that some clause of clauses keeps */
static void
rows_of_clauses(const SiftAggGroup *g, uint64 clauses, const SiftBatchSel *bs, SiftBatchSel *out)
{
	const int	words = (bs->n_raw + 63) / 64;

	memset(out->mask, 0, sizeof(out->mask));
	for (uint64 c = clauses; c != 0; c &= c - 1)
	{
		const uint64 *bits = sift_fmasks_bits(g->fmasks, pg_rightmost_one_pos64(c));

		for (int w = 0; w < words; w++)
			out->mask[w] |= bits[w] & bs->mask[w];
	}
	out->n_active = 0;
	for (int w = 0; w < words; w++)
		out->n_active += pg_popcount64(out->mask[w]);
	out->n_raw = bs->n_raw;
	out->all_active = out->n_active == out->n_raw;
	out->has_sel = false;
}

void
sift_agg_derived_eval(SiftAggDerived *dv, const SiftBatchSel *bs)
{
	if (dv->d->kind == SVD_PG_EXPR)
		sift_agg_pgexpr_derive(dv->pg, dv->pgin, bs, &dv->out);
	else if (dv->d->kind == SVD_NUM_EXPR)
		sift_vn_derive(dv->d, dv->cond, dv->prefix ? &dv->prefix->out.vec : NULL, dv->prefix ? dv->prefix->d->ncond : 0, bs, &dv->out);
	else
		sift_vx_derive(dv->d, dv->src, dv->cond, bs, &dv->out);
}

void
sift_agg_derive_batch(SiftAggGroup *g, SiftAggDerived *derived, int nderive, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	MemoryContext old;
	bool		later = false;

	if (g != NULL)
		g->filtered_batch = NULL;
	for (int k = 0; k < nderive; k++)
		if (g != NULL && g->dclause[k] != 0)
			later = true;
		else
			sift_agg_derived_eval(&derived[k], bs);
	if (!later)
		return;
	old = MemoryContextSwitchTo(g->cx);
	group_filter_eval(g, bs, argvec);
	g->filtered_batch = bs;
	MemoryContextSwitchTo(old);
	for (int k = 0; k < nderive; k++)
		if (g->dclause[k] != 0)
		{
			SiftBatchSel rows;

			rows_of_clauses(g, g->dclause[k], bs, &rows);
			sift_agg_derived_eval(&derived[k], &rows);
		}
}
