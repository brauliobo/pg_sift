/*
 * col/f2/agg/two_preagg_l0.c - shared L0 slab fan-out across multi-arm two-level aggregate cohorts.
 *
 * When a cohort shares a single L0 slab read, the lead arm's pull spec is widened with every
 * compatible peer arm's columns and masks, and each resolved slab batch is fanned out to those
 * peers without re-reading or re-pinning the L0 slab or heap pages.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/agg/two_preagg_int.h"

static bool
same_pull_col(const SiftF2PullCol *a, const SiftF2PullCol *b)
{
	return a->leaf == b->leaf && a->type == b->type && a->scale == b->scale &&
		a->kind == b->kind && a->jtype == b->jtype && a->jbase == b->jbase &&
		a->int_bits == b->int_bits && a->null_raises == b->null_raises && a->nan == b->nan;
}

static int
slab_add_col(SiftF2PullSpec *ps, const SiftF2PullCol *col)
{
	for (int c = 0; c < ps->ncols; c++)
		if (same_pull_col(&ps->col[c], col))
			return c;
	ps->col[ps->ncols] = *col;
	return ps->ncols++;
}

static int
slab_add_mask(SiftF2PullSpec *ps, const SiftF2PullMask *mask)
{
	for (int m = 0; m < ps->nmasks; m++)
		if (ps->mask[m].leaf == mask->leaf)
			return m;
	ps->mask[ps->nmasks] = *mask;
	return ps->nmasks++;
}

void
two_preagg_prepare_slab_fanout(const TwoPreaggCtx *ctxs, const bool *active, int narms, int lead_idx,
							   MemoryContext cx, SiftF2PullSpec *lead_ps, TwoSlabArmMap *smap, bool *slab_shared)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	const UnRun *lead = ctxs[lead_idx].u;
	int			max_cols = lead_ps->ncols;
	int			max_masks = lead_ps->nmasks;

	for (int i = 0; i < narms; i++)
		if (active[i] && i != lead_idx && ctxs[i].u->ps.ngroups == lead->ps.ngroups)
		{
			max_cols += ctxs[i].u->ps.ncols;
			max_masks += ctxs[i].u->ps.nmasks;
		}
	if (max_cols > 0)
	{
		SiftF2PullCol *cols = palloc_array(SiftF2PullCol, max_cols);

		if (lead_ps->ncols > 0)
			memcpy(cols, lead_ps->col, lead_ps->ncols * sizeof(SiftF2PullCol));
		lead_ps->col = cols;
	}
	if (max_masks > 0)
	{
		SiftF2PullMask *masks = palloc_array(SiftF2PullMask, max_masks);

		if (lead_ps->nmasks > 0)
			memcpy(masks, lead_ps->mask, lead_ps->nmasks * sizeof(SiftF2PullMask));
		lead_ps->mask = masks;
	}
	for (int i = 0; i < narms; i++)
	{
		const UnRun *u;

		if (!active[i] || i == lead_idx)
			continue;
		u = ctxs[i].u;
		if (u->ps.ngroups != lead->ps.ngroups)
			continue;
		if (u->ps.ncols > 0)
		{
			smap[i].col_idx = palloc_array(int, u->ps.ncols);
			smap[i].col = palloc0_array(SiftVec, u->ps.ncols);
			for (int j = 0; j < u->ps.ncols; j++)
				smap[i].col_idx[j] = slab_add_col(lead_ps, &u->ps.col[j]);
		}
		if (u->ps.nmasks > 0)
		{
			smap[i].mask_idx = palloc_array(int, u->ps.nmasks);
			smap[i].masks = palloc0_array(SiftVexprMaskIn, u->ps.nmasks);
			for (int k = 0; k < u->ps.nmasks; k++)
				smap[i].mask_idx[k] = slab_add_mask(lead_ps, &u->ps.mask[k]);
		}
		slab_shared[i] = true;
	}
	MemoryContextSwitchTo(old);
}

void
two_preagg_fanout_slab_batch(TwoPreaggCtx *ctxs, int narms, int lead_idx, SiftTwoSharedArm *arms,
							 const TwoSlabArmMap *smap, const bool *slab_shared, const SiftF2ExtBatch *b)
{
	UnRun	   *lead = ctxs[lead_idx].u;

	for (int i = 0; i < narms; i++)
	{
		UnRun	   *u;
		int		   *saved_pcol;
		SiftF2ExtBatch view;

		if (!slab_shared[i])
			continue;
		u = ctxs[i].u;
		two_preagg_batch_flush(&ctxs[i]);
		view = *b;
		for (int j = 0; j < u->ps.ncols; j++)
			smap[i].col[j] = b->col[smap[i].col_idx[j]];
		for (int k = 0; k < u->ps.nmasks; k++)
			smap[i].masks[k] = b->masks[smap[i].mask_idx[k]];
		view.col = smap[i].col;
		view.masks = smap[i].masks;
		arms[i].has_l0_overlay = true;
		saved_pcol = u->pcol;
		u->pull = lead->pull;
		u->pcol = smap[i].col_idx;
		sift_f2_unnest_batch(u, &view);
		u->pcol = saved_pcol;
		u->pull = NULL;
	}
}
