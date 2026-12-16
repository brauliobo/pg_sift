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
pred_zone_leaf(const AggScan *s, const SiftPred *pred, int *leaf_out)
{
	const SiftAggSpec *spec = s->spec;
	const SiftAggCol *fc;
	const SiftColDef *d;
	int			leaf;

	if (pred->vec < 0 || pred->vec >= spec->nfcols)
		return false;
	fc = &spec->fcol[pred->vec];
	if (fc->src != SAGG_SRC_ATTR || fc->jleaf != 0 || fc->derive != 0 || fc->attno <= 0)
		return false;
	leaf = s->first[fc->attno];
	if (leaf < 0)
		return false;
	d = &s->defs[leaf];
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d) ||
		(d->flags & SIFT_COLD_LOSSY) || (d->path != NULL && d->path[0] != '\0'))
		return false;
	switch (pred->op)
	{
		case SPO_IS_NULL:
		case SPO_NOT_NULL:
			*leaf_out = leaf;
			return true;
		case SPO_EQ:
		case SPO_NE:
		case SPO_LT:
		case SPO_LE:
		case SPO_GT:
		case SPO_GE:
		case SPO_IN:
			if (pred->kind == SPK_INT && d->store == SIFT_COLS_INT)
			{
				*leaf_out = leaf;
				return true;
			}
			if (pred->kind == SPK_F64 && (d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8) &&
				(pred->op == SPO_IN || !isnan(pred->f)))
			{
				*leaf_out = leaf;
				return true;
			}
			return false;
		default:
			return false;
	}
}

static bool
pred_zone_all_true(const AggScan *s, const SiftF2Batch *b, const SiftPred *pred)
{
	int			leaf;
	SiftZone	z;
	uint32		nrows;
	SiftColPred cp = {0};
	SiftColValue val = {0};
	SiftColValue in_buf[64];
	SiftColValue *in_vals = NULL;
	ZoneVerdict v;

	if (!pred_zone_leaf(s, pred, &leaf))
		return false;
	if (!b->leaf_zone(b->load_ctx, leaf, &z, &nrows))
		return false;
	cp.col = leaf;
	switch (pred->op)
	{
		case SPO_EQ:
			cp.op = SIFT_COLOP_EQ;
			break;
		case SPO_NE:
			cp.op = SIFT_COLOP_NE;
			break;
		case SPO_LT:
			cp.op = SIFT_COLOP_LT;
			break;
		case SPO_LE:
			cp.op = SIFT_COLOP_LE;
			break;
		case SPO_GT:
			cp.op = SIFT_COLOP_GT;
			break;
		case SPO_GE:
			cp.op = SIFT_COLOP_GE;
			break;
		case SPO_IS_NULL:
			cp.op = SIFT_COLOP_ISNULL;
			break;
		case SPO_NOT_NULL:
			cp.op = SIFT_COLOP_NOTNULL;
			break;
		case SPO_IN:
			cp.op = SIFT_COLOP_IN;
			if (pred->empty_array || pred->set.empty || pred->set.n == 0 || pred->set.has_nan)
				return false;
			in_vals = pred->set.n <= lengthof(in_buf) ? in_buf : palloc_array(SiftColValue, pred->set.n);
			for (uint32 i = 0; i < pred->set.n; i++)
			{
				in_vals[i] = (SiftColValue) {0};
				if (pred->kind == SPK_INT)
					in_vals[i].v.i = pred->set.values[i].i;
				else
					in_vals[i].v.f = pred->set.values[i].f;
			}
			cp.nvals = (int) pred->set.n;
			cp.vals = in_vals;
			v = sift_f2_zone_verdict(&s->defs[leaf], &cp, &z, nrows, false, NULL);
			if (in_vals != in_buf)
				pfree(in_vals);
			return v == Z_ALL;
		default:
			return false;
	}
	if (pred->op != SPO_IS_NULL && pred->op != SPO_NOT_NULL)
	{
		if (pred->kind == SPK_INT)
			val.v.i = pred->i;
		else
			val.v.f = pred->f;
		cp.nvals = 1;
		cp.vals = &val;
	}
	return sift_f2_zone_verdict(&s->defs[leaf], &cp, &z, nrows, false, NULL) == Z_ALL;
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
	mark_vec_non_filter(s, s->scope_member);
	for (int v = 0; v < fvec; v++)
		mark_vec_non_filter(s, s->argvec[v]);
	for (int k = 0; k < s->nderived; k++)
	{
		bool		only_fcol = false;

		for (int i = 0; i < spec->nfcols; i++)
			if (spec->fcol[i].derive == k + 1)
				only_fcol = true;
		if (!only_fcol)
			mark_vec_non_filter(s, &s->derived[k].out.vec);
	}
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
				provable = pred_zone_leaf(s, &cl->pred[p], &leaf);
			else if (grp < 0 || grp >= 32)
				provable = false;
			else if (!((checked_groups >> grp) & 1))
			{
				bool		any_ok = false;

				checked_groups |= 1u << grp;
				for (int q = 0; q < cl->npred && !any_ok; q++)
					if (cl->pred[q].group == grp)
						any_ok = pred_zone_leaf(s, &cl->pred[q], &leaf);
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
