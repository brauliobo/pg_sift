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

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"

#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/pipe.h"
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

typedef struct LateRow
{
	AggScan	   *s;
	const ColView *views;
	const uint64 *tid;
	const AggRaises *r;
	int			off;
	int			i;
} LateRow;

/* the row reached the groups or a condition of the join that read the value of its column k: that error is the statement's */
static void
raise_late_row(const void *arg, int k)
{
	const LateRow *lr = arg;

	sift_f2_agg_raise_row(lr->s, &lr->s->cols[k], lr->views, lr->tid, lr->off + lr->i);
}

static int	derived_raising(const AggScan *s, const AggRaises *r, const SiftAggDerived *dv, int i);

/* the column k of the scan whose cast raised in row i that the vector v of the batch is, or a derivation of it reads first (-1: none) */
static int
vec_raising(const AggScan *s, const AggRaises *r, const SiftVec *v, int i)
{
	for (int k = 0; k < s->ncols; k++)
		if (v == &s->cols[k].vec)
			return sift_f2_agg_col_raises(s, r, k, i) ? k : -1;
	for (int k = 0; k < s->nderived; k++)
		if (v == &s->derived[k].out.vec)
			return derived_raising(s, r, &s->derived[k], i);
	return -1;
}

static int
derived_raising(const AggScan *s, const AggRaises *r, const SiftAggDerived *dv, int i)
{
	int			k = dv->src != NULL ? vec_raising(s, r, dv->src, i) : -1;

	if (k < 0 && dv->prefix != NULL)
		k = derived_raising(s, r, dv->prefix, i);
	for (int c = 0; k < 0 && c < dv->d->ncond; c++)
		k = vec_raising(s, r, dv->cond[c], i);
	for (int c = 0; k < 0 && dv->pg != NULL && c < dv->pg->nin; c++)
		k = vec_raising(s, r, dv->pgin[c], i);
	return k;
}

static int
slot_raising(const AggScan *s, const AggRaises *r, int slot, int i)
{
	return slot < s->pipe->nfact ? vec_raising(s, r, s->fact[slot], i) : -1;
}

/* the first column whose cast raised in row i that conds read, left to right (-1: none) */
static int
conds_raising(const AggScan *s, const AggRaises *r, const void *conds, int i)
{
	foreach_node(Var, v, pull_var_clause((Node *) conds, PVC_RECURSE_PLACEHOLDERS))
	{
		const int	k = slot_raising(s, r, s->pipe->rslot[v->varattno - 1], i);

		if (k >= 0)
			return k;
	}
	return -1;
}

/* the first column whose cast raised in row i that the bounds of the series read: computed for the row before the dimensions (-1: none) */
static int
series_raising(const AggScan *s, const AggRaises *r, int i)
{
	const SiftAggExt *x = s->spec->ext;

	return x->series.lo > 0 ? conds_raising(s, r, list_make2(list_nth(x->kexpr, x->series.lo - 1), list_nth(x->kexpr, x->series.hi - 1)), i) : -1;
}

/* the first column whose cast raised in row i that a key of dimension d reads: PostgreSQL hashes it for the pairs that reach the dimension (-1: none) */
static int
key_raising(const AggScan *s, const AggRaises *r, int d, int i)
{
	const SiftAggXDim *xd = &s->spec->ext->dim[d];
	int			k = -1;

	for (int j = 0; k < 0 && j < xd->nkeys; j++)
		k = sift_agg_xdim_key_is_col(xd, j) ? slot_raising(s, r, s->pipe->fslot[d][j], i) : conds_raising(s, r, list_nth(s->spec->ext->kexpr, xd->kx[j] - 1), i);
	return k;
}

/* the place, from 1, of the first of the conditions that reads in row i a value whose cast raised (0: none), and in *k the column it reads first */
static uint32
first_raising(const AggScan *s, const AggRaises *r, List *conds, int i, int *k)
{
	foreach_ptr(Expr, e, conds)
		if ((*k = conds_raising(s, r, e, i)) >= 0)
			return (uint32) foreach_current_index(e) + 1;
	return 0;
}

/* the keys and conditions of the join that read in row i a value whose cast raised (SiftAggPipeGate.key_col, first): PostgreSQL evaluates them on the pairs of the row, in order */
static void
join_raising(const AggScan *s, const AggRaises *r, int i, SiftAggPipeGate *g)
{
	const SiftAggExt *x = s->spec->ext;

	for (int d = 0; d < x->ndims; d++)
		g->key_col[d] = key_raising(s, r, d, i) + 1;
	for (int d = -1; d < x->ndims; d++)
		g->first[d + 1] = first_raising(s, r, d < 0 ? x->resid : x->on[d], i, &g->first_col[d + 1]);
}

static bool
col_lazy_jexpr(const AggScan *s, int k)
{
	return k >= 0 && s->cols[k].jmember > 0 && s->cols[k].member != NULL && s->cols[k].member->length;
}

/* the first non-lazy column whose cast raised in row i that jexpr reads (-1: none); lazy_out set when a lazy-raisable column raised in jexpr */
static int
jexpr_raising(const AggScan *s, const AggRaises *r, int i, bool *lazy_out)
{
	foreach_node(Var, v, pull_var_clause((Node *) s->spec->ext->jexpr, PVC_RECURSE_PLACEHOLDERS))
	{
		const int	k = slot_raising(s, r, s->pipe->rslot[v->varattno - 1], i);

		if (k < 0)
			continue;
		if (!col_lazy_jexpr(s, k))
			return k;
		if (lazy_out != NULL)
			*lazy_out = true;
	}
	return -1;
}

static Node *
late_jexpr_mutator(Node *n, const LateRow *lr)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const int	k = slot_raising(lr->s, lr->r, lr->s->pipe->rslot[v->varattno - 1], lr->i);

		if (col_lazy_jexpr(lr->s, k))
		{
			Expr	   *re = sift_f2_agg_member_raise_expr(lr->s, &lr->s->cols[k], lr->views, lr->tid, lr->off + lr->i);

			if (re != NULL)
				return (Node *) re;
		}
		return copyObject(n);
	}
	return expression_tree_mutator(n, late_jexpr_mutator, (void *) lr);
}

static void
raise_late_jexpr(const void *arg, SiftAggPipe *p, SiftAggPipeBatch *b)
{
	const LateRow *lr = arg;

	foreach_ptr(Expr, je, p->spec->ext->jexpr)
	{
		Expr	   *rewritten;
		MemoryContext old;

		if (conds_raising(lr->s, lr->r, je, lr->i) < 0)
			continue;
		old = MemoryContextSwitchTo(lr->s->batch_cx);
		rewritten = (Expr *) late_jexpr_mutator((Node *) je, lr);
		MemoryContextSwitchTo(old);
		sift_agg_pipe_eval_expr(p, b, rewritten);
	}
}

/*
 * the first column whose cast raised in row i that a key or an aggregate of the groups, an expression of the joined rows or the row of a row Top-N reads (-1: none): PostgreSQL computes them for
 * each pair that reaches them
 */
static int
groups_raising(const AggScan *s, const AggRaises *r, int i, bool *lazy_jexpr)
{
	const SiftAggPipe *p = s->pipe;
	const int	fvec = sift_agg_spec_fvec(s->spec);
	int			k = jexpr_raising(s, r, i, lazy_jexpr);

	for (int j = 0; k < 0 && j < s->spec->nkeys; j++)
		k = slot_raising(s, r, p->key_slot[j], i);
	for (int j = 0; k < 0 && j < fvec; j++)
		if (sift_agg_vec_fclause(s->spec, j) == 0 && p->arg_slot[j] >= 0)
			k = slot_raising(s, r, p->arg_slot[j], i);
	for (int c = 0; k < 0 && s->rows != NULL && c < s->ncols; c++)
		k = sift_f2_agg_col_raises(s, r, c, i) ? c : -1;
	return k;
}

typedef struct ScanRaiseCtx { const AggScan *s; const AggRaises *r; int i; } ScanRaiseCtx;

static int
scan_slot_raising(void *arg, int slot)
{
	const ScanRaiseCtx *c = arg;

	return slot_raising(c->s, c->r, slot, c->i);
}

static int *
pipe_filter_raising(const AggScan *s, const AggRaises *r, int i)
{
	ScanRaiseCtx ctx = {.s = s, .r = r, .i = i};

	return sift_agg_pipe_filter_raising(s->pipe, scan_slot_raising, &ctx);
}

static void
join_derive(const AggScan *s, bool *joined, int slot)
{
	for (const SiftAggDerived *dv = slot >= s->ncols && slot < s->ncols + s->nderived ? &s->derived[slot - s->ncols] : NULL; dv != NULL; dv = dv->prefix)
		joined[dv - s->derived] = true;
}

/*
 * the derived columns of row i of the batch a key or a condition of the join reads (with the derivations they multiply) but those that read a value whose cast raised; the other derivations and
 * the bins for no row, as the row goes through the join only to raise its error, and a value PostgreSQL computes with the cast must not raise first from the NULL its read left
 */
static void
derive_joined(AggScan *s, const AggRaises *r, int i)
{
	const SiftAggExt *x = s->spec->ext;
	const SiftBatchSel none = {.n_raw = s->bs.n_raw};
	bool	   *joined = palloc0(Max(s->nderived, 1) * sizeof(bool));

	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k))
				join_derive(s, joined, s->pipe->fslot[d][k]);
	for (int c = 0; c < x->nrcol; c++)
		join_derive(s, joined, s->pipe->rslot[c]);
	for (int c = 0; c < s->spec->nfcols; c++)
		if (s->pipe->arg_slot[sift_agg_spec_fvec(s->spec) + c] >= 0)
			join_derive(s, joined, s->pipe->arg_slot[sift_agg_spec_fvec(s->spec) + c]);
	for (int k = 0; k < s->nderived; k++)
		sift_agg_derived_eval(&s->derived[k], joined[k] && derived_raising(s, r, &s->derived[k], i) < 0 ? &s->bs : &none);
	sift_f2_agg_bin_keys(s, &none);
	pfree(joined);
}

/*
 * The rows of a star join whose casts raise, in their order: the error of a batch qual's cast at once, as PostgreSQL tests the quals of the fact table before the join, and so the error of a value
 * the bounds of a series read; another row whose error is a read of a row the quals keep goes alone through the pipe, and raises when a pair of it reaches a key or a condition of the join that
 * reads the value, or the groups when they read it (a row the join drops raises nothing). The rows that reached the groups that way leave the batch; a row whose value only conditions of the join read stays,
 * with the NULL its read left, which those conditions never see
 */
bool
sift_f2_agg_pipe_raise_row(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int n, int i)
{
	LateRow		lr = {s, views, tid, r, off, i};
	SiftAggPipeGate g = {.raise = raise_late_row,.raise_arg = &lr};
	int			k;
	int		   *fcol = NULL;

	bool		lazy_jexpr = false;

	if ((r->where[i >> 6] >> (i & 63)) & 1)
		sift_f2_agg_raise_at(s, views, tid, r, off, i);
	if ((k = series_raising(s, r, i)) >= 0)
		raise_late_row(&lr, k);
	join_raising(s, r, i, &g);
	g.groups_col = groups_raising(s, r, i, &lazy_jexpr);
	g.raise_groups = g.groups_col >= 0;
	if (lazy_jexpr)
		g.raise_jexpr = raise_late_jexpr;
	if (!g.raise_groups)
		g.filter_col = (fcol = pipe_filter_raising(s, r, i));
	if (!sift_agg_gate_reads(&g))
	{
		if (fcol != NULL)
			pfree(fcol);
		return g.raise_groups;
	}
	memset(s->bs.mask, 0, sizeof(s->bs.mask));
	s->bs.mask[i >> 6] = UINT64CONST(1) << (i & 63);
	s->bs.n_active = 1;
	s->bs.all_active = n == 1;
	s->bs.has_sel = false;
	derive_joined(s, r, i);
	sift_agg_pipe_run_gated(s->pipe, s->fact, &s->bs, &g);
	if (fcol != NULL)
		pfree(fcol);
	return g.raise_groups;
}


/* Pre-filter batch rows by equi/semi dimensions ahead of raising WHERE casts when cut_equi_only holds. */
bool
sift_f2_agg_cut_equi_filter(AggScan *s, int n)
{
	SiftAggPipe *p = s->pipe;
	const SiftAggExt *x = s->spec->ext;
	const int	nd = x->elem.semi ? p->ndims : x->td_after;
	uint32		active = 0;

	for (int d = 0; d < nd; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		SiftStarProbe pr = {.n = (uint16) n,.active = s->bs.mask};

		if (p->dim[d] == NULL || p->found[d] != NULL ||
			(xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) ||
			xd->first_row || xd->probed || xd->nkeys == 0)
			continue;
		for (int k = 0; k < xd->nkeys; k++)
		{
			const int	slot = p->fslot[d][k];

			if (!sift_agg_xdim_key_is_col(xd, k) || xd->fsrc[k] != SAGG_SRC_ATTR || slot < 0 || slot >= s->ncols)
				return true;
			pr.key[k] = s->fact[slot];
		}
		sift_star_probe(p->dim[d], &pr, p->match);
		sift_star_apply(p->dim[d], p->match, NULL, (uint16) n, s->bs.mask);
	}
	for (int w = 0; w < (n + 63) / 64; w++)
		active += pg_popcount64(s->bs.mask[w]);
	s->bs.n_active = (uint16) active;
	s->bs.all_active = active == (uint32) n;
	s->bs.has_sel = false;
	return active > 0;
}

