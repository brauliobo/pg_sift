/*
 * col/f2/agg/scan_filter.c - per-granule zone proofs for aggregate FILTER (WHERE ...) clauses.
 *
 * When a granule's zone, NULL-coverage (nnull == 0 / nnull == nrows), and exception/column-delta
 * checks prove a FILTER clause TRUE for every row in the granule, the scan skips evaluating that
 * clause and skips decoding/filling any column read exclusively by proven-TRUE FILTER clauses.
 */
/* check-memory: allow-allocs arrays here follow the FILTER clauses and columns of one statement, not rows */
#include "postgres.h"

#include <math.h>

#include "port/pg_bitutils.h"

#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/f2.h"

static bool
pred_zone_all_true(const AggScan *s, const SiftF2Batch *b, const SiftPred *pred)
{
	int			leaf;
	SiftZone	z;
	uint32		nrows;

	if (!sift_agg_filter_pred_zone_leaf(s->spec, s->first, s->defs, -1, pred, &leaf))
		return false;
	if (!b->leaf_zone(b->load_ctx, leaf, &z, &nrows))
		return false;
	return sift_agg_filter_pred_zone_match(&s->defs[leaf], leaf, pred, &z, nrows, true);
}

static bool
clause_zone_all_true(const AggScan *s, const SiftF2Batch *b, const SiftClause *cl)
{
	uint32		checked_groups = 0;

	if (cl->npred <= 0)
		return false;
	for (int p = 0; p < cl->npred; p++)
	{
		const int	grp = cl->pred[p].group;

		if (grp == 0)
		{
			if (!pred_zone_all_true(s, b, &cl->pred[p]))
				return false;
			continue;
		}
		if (grp < 0 || grp >= 32)
			return false;
		if ((checked_groups >> grp) & 1)
			continue;
		checked_groups |= 1u << grp;
		{
			bool		any_true = false;

			for (int q = 0; q < cl->npred && !any_true; q++)
				if (cl->pred[q].group == grp)
					any_true = pred_zone_all_true(s, b, &cl->pred[q]);
			if (!any_true)
				return false;
		}
	}
	return true;
}

static void
mark_vec_non_filter(AggScan *s, const SiftVec *v)
{
	if (v == NULL)
		return;
	for (int k = 0; k < s->ncols; k++)
		if (&s->cols[k].vec == v)
		{
			s->cols[k].non_filter_use = true;
			return;
		}
	for (int k = 0; k < s->nderived; k++)
		if (&s->derived[k].out.vec == v)
		{
			const SiftAggDerived *dv = &s->derived[k];

			mark_vec_non_filter(s, dv->src);
			if (dv->prefix != NULL)
				mark_vec_non_filter(s, &dv->prefix->out.vec);
			for (int c = 0; c < dv->d->ncond; c++)
				mark_vec_non_filter(s, dv->cond[c]);
			for (int c = 0; dv->pg != NULL && c < dv->pg->nin; c++)
				mark_vec_non_filter(s, dv->pgin[c]);
			return;
		}
}

void
sift_f2_agg_filter_proof_setup(AggScan *s)
{
	const SiftAggSpec *spec = s->spec;
	const int	fvec = sift_agg_spec_fvec(spec);
	bool		any_provable = false;

	if (spec->nfilters <= 0 || spec->nfilters > 64 || s->pipe != NULL || s->emit != NULL || s->rows != NULL || s->gate != NULL)
		return;
	for (int k = 0; k < s->ncols; k++)
	{
		AggCol	   *c = &s->cols[k];

		if (c->stage < SAGG_STAGE_GROUP_FILTER || c->gates != 0 || c->attno == SIFT_AGG_SCORE_ATTNO)
			c->non_filter_use = true;
	}
	for (int i = 0; i < spec->nkeys; i++)
		mark_vec_non_filter(s, s->keyvec[i]);
	for (int b = 0; b < s->nbins; b++)
		mark_vec_non_filter(s, s->bins[b].src);
	mark_vec_non_filter(s, s->scope_member);
	for (int v = 0; v < fvec; v++)
		mark_vec_non_filter(s, s->argvec[v]);
	/* sift_f2_agg_derive_columns evaluates every derived vector unconditionally */
	for (int k = 0; k < s->nderived; k++)
		mark_vec_non_filter(s, &s->derived[k].out.vec);
	if (s->gate_clause == NULL)
	{
		s->gate_clause = palloc(sizeof(SiftClause) * spec->nfilters);
		for (int f = 0; f < spec->nfilters; f++)
			if (!sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &s->gate_clause[f]))
			{
				s->gate_clause = NULL;
				return;
			}
	}
	for (int f = 0; f < spec->nfilters; f++)
	{
		const SiftClause *cl = &s->gate_clause[f];
		uint32		checked_groups = 0;
		bool		provable = cl->npred > 0;

		for (int p = 0; p < cl->npred && provable; p++)
		{
			int			leaf;
			const int	grp = cl->pred[p].group;

			if (grp == 0)
				provable = sift_agg_filter_pred_zone_leaf(s->spec, s->first, s->defs, -1, &cl->pred[p], &leaf);
			else if (grp < 0 || grp >= 32)
				provable = false;
			else if (!((checked_groups >> grp) & 1))
			{
				bool		any_ok = false;

				checked_groups |= 1u << grp;
				for (int q = 0; q < cl->npred && !any_ok; q++)
					if (cl->pred[q].group == grp)
						any_ok = sift_agg_filter_pred_zone_leaf(s->spec, s->first, s->defs, -1, &cl->pred[q], &leaf);
				provable = any_ok;
			}
		}
		if (provable)
		{
			s->fclause_provable |= UINT64CONST(1) << f;
			any_provable = true;
		}
		for (int p = 0; p < cl->npred; p++)
		{
			const int	vec = cl->pred[p].vec;

			if (vec < 0 || vec >= spec->nfcols)
				continue;
			for (int k = 0; k < s->ncols; k++)
				if (&s->cols[k].vec == s->argvec[fvec + vec])
					s->cols[k].fclause_reads |= UINT64CONST(1) << f;
		}
	}
	if (!any_provable)
		return;
	for (int k = 0; k < s->ncols; k++)
	{
		AggCol	   *c = &s->cols[k];

		if (c->lane && k > 0)
		{
			c->non_filter_use = s->cols[k - 1].non_filter_use;
			c->fclause_reads = s->cols[k - 1].fclause_reads;
		}
	}
}

void
sift_f2_agg_batch_prove_filters(AggScan *s, const SiftF2Batch *b)
{
	uint64		mask = 0;

	s->batch_filter_all_true = 0;
	if (s->fclause_provable == 0 || s->gate_clause == NULL || b == NULL || b->leaf_zone == NULL || b->load_ctx == NULL)
		return;
	for (uint64 rem = s->fclause_provable; rem != 0; rem &= rem - 1)
	{
		const int	f = pg_rightmost_one_pos64(rem);

		if (clause_zone_all_true(s, b, &s->gate_clause[f]))
			mask |= UINT64CONST(1) << f;
	}
	s->batch_filter_all_true = mask;
}

void
sift_f2_agg_fill_elided_slice(void *arg)
{
	const AggSliceFill *f = arg;
	AggScan	   *s = f->s;
	MemoryContext old = MemoryContextSwitchTo(f->cx);
	uint64	  **raises = NULL;

	for (int i = 0; i < s->ncols; i++)
		if (!s->cols[i].lane && sift_f2_agg_col_elided(s, &s->cols[i]))
		{
			sift_f2_agg_ensure_col_leaves(s, i, s->bs.mask, false);
			sift_f2_agg_fill_one_col(s, i, f->views, f->tid, f->score, f->part_gen, f->off, f->n, s->bs.mask, s->bs.n_active, &raises);
		}
	MemoryContextSwitchTo(old);
}
