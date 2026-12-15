/*
 * col/f2/agg/preagg_scope.c - Common scope composition for preaggregate binders.
 */
#include "postgres.h"

#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_scope.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/preagg/path.h"

bool
sift_agg_preagg_scope_bind(const SiftScopeWeights *weights,
						   const SiftF2GranOffer *o,
						   const SiftPreaggCubeDesc *cd,
						   int raw_leaf,
						   SiftPreaggScopeBind *out)
{
	const SiftColSchema *schema = o->schema;
	const SiftColDef *sd;
	int			phys;
	SiftPreaggDimKind skind;
	int			dim;

	*out = (SiftPreaggScopeBind) {.mode = SIFT_PSCOPE_NONE, .scope_dim = -1, .weights = NULL};
	if (weights == NULL)
		return true;
	if (raw_leaf < 0 || raw_leaf >= schema->ncols)
		return false;
	sd = &schema->cols[raw_leaf];
	if (!sift_agg_preagg_row_dim(sd))
		return false;
	skind = sift_preagg_dimension_kind(sd);
	if (skind != SIFT_PDIM_INT64 && skind != SIFT_PDIM_DICT32)
		return false;
	phys = sift_f2_offer_leaf(o, raw_leaf);
	if (phys < 0)
		return false;
	dim = sift_agg_preagg_find_dim_kind(cd, phys, skind);
	if (dim < 0)
		return false;
	out->mode = sift_f2_agg_unit_weights(weights) ? SIFT_PSCOPE_MEMBERSHIP : SIFT_PSCOPE_MULTIPLICITY;
	out->scope_dim = dim;
	out->weights = weights;
	return true;
}

uint32
sift_agg_preagg_scope_cell_mult(const SiftPreaggScopeBind *sb,
								const SiftPreaggCubeDesc *cd,
								const SiftKeyDict *dicts,
								const SiftPreaggGroupHdr *grp)
{
	uint32		w;

	if (sb->mode == SIFT_PSCOPE_NONE || sb->weights == NULL)
		return 1;
	w = sift_agg_preagg_scope_cell_weight(sb->weights, cd, dicts, sb->scope_dim, grp);
	if (sb->mode == SIFT_PSCOPE_MEMBERSHIP)
		return w > 0 ? 1 : 0;
	return w;
}

bool
sift_agg_preagg_scope_scale_cell(const SiftPreaggScopeBind *sb,
								 const SiftAggSpec *spec,
								 AggAcc *acc, uint32 mult)
{
	if (sb->mode != SIFT_PSCOPE_MULTIPLICITY || mult <= 1)
		return true;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		/* Set semantics: COUNT(DISTINCT ...) is idempotent under join multiplicity >= 1 */
		if (a->kind == SAGG_COUNT_DISTINCT)
			continue;
		if (!sift_agg_scope_scale_acc(a, &acc[j], mult))
			return false;
	}
	return true;
}
