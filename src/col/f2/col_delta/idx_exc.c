/*
 * col/f2/col_delta/idx_exc.c - exception list merging for column delta patches (col/f2/col_delta/idx.h).
 */
#include "postgres.h"

#include "col/f2/col_delta/idx.h"

void
sift_cdi_collect_group_leaf_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	GroupLeafCollectCtx *c = arg;

	(void) kind;
	(void) elem_count;
	(void) cell;
	if (elem_idx != 0 || leaf_idx >= c->ncols)
		return;
	if (!c->seen[leaf_idx] && c->n < c->max_out)
	{
		c->seen[leaf_idx] = true;
		c->out[c->n++] = (int) leaf_idx;
	}
	if (is_elem && c->parent != NULL)
	{
		int16		pcol = c->parent[leaf_idx];

		if (pcol >= 0 && pcol < c->ncols && !c->seen[pcol] && c->n < c->max_out)
		{
			c->seen[pcol] = true;
			c->out[c->n++] = (int) pcol;
		}
	}
}

/* The leaves of the granule's patches that the scan prunes by, each once and ascending: their exceptions; returns how many (at most ncols) */
static int
pruned_leaf_excs(const SiftColDeltaGranMap *gm, const bool *pruned_leaf, int ncols, SiftVariantExcSummary *out)
{
	SiftColDeltaPatchIter it;
	bool	   *seen = palloc0(Max(ncols, 1));
	int			n = 0;

	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
		{
			int		   *gleaves = palloc(Max(ncols, 1) * sizeof(int));
			GroupLeafCollectCtx ctx = {.parent = NULL,.ncols = ncols,.out = gleaves,.max_out = ncols,.seen = palloc0(Max(ncols, 1))};

			sift_cdi_walk_group(p, sift_cdi_collect_group_leaf_cb, &ctx);
			for (int i = 0; i < ctx.n; i++)
			{
				int			leaf = gleaves[i];

				if (leaf >= 0 && leaf < ncols && pruned_leaf[leaf])
					seen[leaf] = true;
			}
			pfree(ctx.seen);
			pfree(gleaves);
		}
		else
		{
			int			leaf = p->attnum - 1;

			if (leaf >= 0 && leaf < ncols && pruned_leaf[leaf])
				seen[leaf] = true;
		}
	}
	for (int leaf = 0; leaf < ncols; leaf++)
		if (seen[leaf])
			out[n++] = (SiftVariantExcSummary) {
				.granule = gm->granule_id,
				.col = (uint16) leaf,
				.class_flags = (uint16) (SIFT_EXC_CLS_VALID | (1u << SIFT_COLTAG_UNKNOWN))
			};
	pfree(seen);
	return n;
}

static int
exc_cmp(const SiftVariantExcSummary *a, const SiftVariantExcSummary *b)
{
	return a->granule != b->granule ? (a->granule < b->granule ? -1 : 1) : (a->col < b->col ? -1 : a->col > b->col);
}

/* exc is ascending by (granule, col), and so are the granules of the map and the patches of a granule: one merge keeps the result ascending, an exception both name once */
const SiftVariantExcSummary *
sift_cdi_exceptions(const SiftColDeltaPartMap *map, const SiftVariantExcSummary *exc, int nexc, const bool *pruned_leaf, int ncols, int *nout)
{
	SiftVariantExcSummary *out,
			   *cds;
	int			extra = 0,
				n = 0,
				i = 0;

	*nout = nexc;
	if (map == NULL)
		return exc;
	cds = palloc(Max(ncols, 1) * sizeof(SiftVariantExcSummary));
	for (uint32 gi = 0; gi < map->ndirty_granules; gi++)
		extra += pruned_leaf_excs(&map->grans[gi], pruned_leaf, ncols, cds);
	if (extra == 0)
	{
		pfree(cds);
		return exc;
	}
	out = palloc((nexc + extra) * sizeof(SiftVariantExcSummary));
	for (uint32 gi = 0; gi < map->ndirty_granules; gi++)
	{
		int			ncd = pruned_leaf_excs(&map->grans[gi], pruned_leaf, ncols, cds);

		for (int k = 0; k < ncd; k++)
		{
			int			c = 1;

			while (i < nexc && (c = exc_cmp(&exc[i], &cds[k])) < 0)
				out[n++] = exc[i++];
			if (i < nexc && c == 0)
				i++;
			out[n++] = cds[k];
		}
	}
	pfree(cds);
	while (i < nexc)
		out[n++] = exc[i++];
	*nout = n;
	return out;
}
