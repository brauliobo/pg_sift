/*
 * col/f2/agg/preagg_patch.c - column-delta patch handling for SEC_PREAGG version 2 granules.
 */
/* check-memory: allow-allocs patch buffers follow the rows of one granule, not the rows of the table */
#include "postgres.h"

#include "col/f2/agg/preagg_internal.h"
#include "table/f2/col_delta/col_delta.h"

/* Whether a column delta of the granule may change leaf of the scan (-1: none, as count(*) reads) */
static bool
leaf_patched(const SiftF2GranOffer *o, int leaf)
{
	return o->patch != NULL && leaf >= 0 && (o->patch_attno == NULL || (o->patch->attnum_bloom & sift_cd_att_bit(o->patch_attno[leaf])) != 0);
}

/* An aggregate of a patched leaf the cube still answers: the sum or the count of an integer measure whose least and greatest it does not read (a line reads them to prove its type) */
static bool
repatchable(const PartBind *pb, int j)
{
	const AggBind *b = &pb->agg[j];

	return b->src == ASRC_MEAS && pb->pp->cube[pb->cube].meas_kind[b->idx] == SIFT_PMEAS_INT64 && !((pb->reads.minmax >> b->idx) & 1);
}

/* The cube answers a granule its column deltas patched when they leave every key and predicate as stored, and every aggregate of a patched leaf is one it corrects */
bool
sift_agg_preagg_patch_answerable(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o)
{
	if (o->patch == NULL)
		return true;
	if (o->patch_attno == NULL)
		return false;
	for (int i = 0; i < pa->spec->nkeys; i++)
		if (pa->key_leaf[i] >= 0 && leaf_patched(o, pa->key_leaf[i]))
			return false;
	if (pa->spec->ext != NULL)
	{
		for (int dim = 0; dim < pa->spec->ext->ndims; dim++)
		{
			const SiftAggXDim *xd = &pa->spec->ext->dim[dim];

			for (int k = 0; k < xd->nkeys; k++)
				if (leaf_patched(o, pa->first[xd->fatt[k]]))
					return false;
		}
	}
	for (int k = 0; k < o->npreds; k++)
		if (leaf_patched(o, o->preds[k].col))
			return false;
	if (!sift_agg_preagg_quals_patched(pb, o))
		return false;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src != ASRC_RESIDUAL && leaf_patched(o, pa->agg_leaf[j]) && (pa->spec->agg[j].arg.jleaf > 0 || !repatchable(pb, j)))
			return false;
	for (int c = 0; c < pa->spec->nfcols; c++)
		if (pa->spec->fcol[c].src == SAGG_SRC_ATTR && (pb->fcol_dim[c] >= 0 || pb->has_cond_stream || pb->residual_fclause_mask != 0))
		{
			const SiftAggCol *fc = &pa->spec->fcol[c];
			const int	fleaf = fc->jleaf > 0 ? fc->jleaf - 1 : pa->first[fc->attno];

			if (leaf_patched(o, fleaf))
				return false;
		}
	return true;
}

/* The patches of measure m (attribute attno) at the rows the snapshot still sees, as the rows and their new values; false when a value is not an integer */
static bool
measure_patches(const SiftF2GranOffer *o, int16 attno, const uint16 *dead, int ndead, uint16 *rows, int64 *values, bool *isnull, uint16 *n)
{
	SiftColDeltaPatchIter it;
	int			d = 0;

	sift_col_delta_patches_of(&it, o->patch, attno);
	*n = 0;
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		while (d < ndead && dead[d] < p->row_ordinal)
			d++;
		if (d < ndead && dead[d] == p->row_ordinal)
			continue;
		if (!(p->flags & SIFT_CDCOL_IS_NULL) && SIFT_CDCOL_KIND(p->flags) != SIFT_CELL_INT)
			return false;
		rows[*n] = p->row_ordinal;
		values[*n] = p->val.i;
		isnull[(*n)++] = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
	}
	return true;
}

/* The sums of the measures the column deltas of the granule patched, moved from the values the granule stores to the patched ones */
bool
sift_agg_preagg_repatch_cells(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, SiftPreaggGran *gran, const uint16 *dead, int ndead)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	uint32		done = 0;
	uint16	   *rows = palloc(o->gd->nrows * sizeof(uint16));
	int64	   *values = palloc(o->gd->nrows * sizeof(int64));
	bool	   *isnull = palloc(o->gd->nrows);

	for (int j = 0; j < pa->spec->naggs; j++)
	{
		const int	m = pb->agg[j].idx;
		bool	   *want;
		SiftGranuleView v;
		uint16		n;

		if (!leaf_patched(o, pa->agg_leaf[j]) || ((done >> m) & 1))
			continue;
		done |= UINT32_C(1) << m;
		if (!measure_patches(o, o->patch_attno[pa->agg_leaf[j]], dead, ndead, rows, values, isnull, &n))
			return false;
		if (n == 0)
			continue;
		want = palloc0(o->part->hdr.ncols);
		for (int d = 0; d < cd->ndims; d++)
			want[cd->dim_leaf[d]] = true;
		want[cd->meas_leaf[m]] = true;
		v = sift_agg_correction_view(o, want);
		if (!sift_preagg_v2_repatch(cd, gran, &v, m, rows, values, isnull, n))
			return false;
	}
	return true;
}
