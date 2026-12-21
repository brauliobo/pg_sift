/*
 * col/f2/agg/preagg_source_preds.c - predicate coverage checks for preagg cubes and layouts.
 */
#include "postgres.h"

#include "nodes/bitmapset.h"

#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/pred/pred.h"

bool
sift_preagg_cube_covers_preds(const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o,
							  const SiftColSchema *schema, const SiftColPred *preds, int npred,
							  const Bitmapset *implied, struct SiftPredSet *psets,
							  int *uncovered_out, bool *decided_ok_out)
{
	const SiftColSchema *sc = o != NULL ? o->schema : schema;
	int			uncovered = 0;
	bool		decided_ok = true;

	for (int k = 0; k < npred; k++)
	{
		const SiftColPred *p = &preds[k];
		const int	phys = o != NULL ? sift_f2_offer_leaf(o, p->col) : p->col;
		const SiftColDef *d = &sc->cols[p->col];
		bool		in_cube = bms_is_member(k, implied);

		for (int dim = 0; !in_cube && dim < cd->ndims; dim++)
			if (cd->dim_leaf[dim] == phys && sift_agg_preagg_pred_on_dim(d, p, cd->dim_kind[dim]))
				in_cube = true;
		if (in_cube)
			continue;
		uncovered++;
		if (o != NULL && o->preds == preds && k < o->npreds)
		{
			if (o->decided != NULL && o->decided[k])
				continue;
			if (o->gd != NULL)
			{
				if (o->zones != NULL)
				{
					const bool	zexc = o->exceptions != NULL ? o->exceptions[k] : false;
					struct SiftPredSet *pset = psets != NULL ? &psets[k] : (o->psets != NULL ? &o->psets[k] : NULL);

					if (o->zones[k] == NULL ||
						sift_f2_zone_verdict(d, p, o->zones[k], o->gd->nrows, zexc, pset) != Z_ALL)
						decided_ok = false;
				}
				continue;
			}
		}
		else if (o != NULL && o->gd != NULL)
			continue;
		decided_ok = false;
	}
	if (uncovered_out != NULL)
		*uncovered_out = uncovered;
	if (decided_ok_out != NULL)
		*decided_ok_out = decided_ok;
	return uncovered == 0 || (o != NULL && decided_ok);
}

bool
sift_preagg_plan_layout_preds_ok(const SiftPreaggPlanPredQuery *q)
{
	const SiftPreaggBindLayout *layout = q->layout;
	const SiftF2GranOffer *o = q->offer;
	const bool	all_pass = q->npred == 0 || (o != NULL && o->rows_pass);
	const bool	have_decided = o != NULL && o->decided != NULL && o->npreds == q->npred;
	const bool	have_zones = o != NULL && !have_decided && o->zones != NULL &&
		o->preds == q->preds && o->npreds == q->npred && o->gd != NULL;

	if (layout == NULL || layout->ncubes <= 0)
		return false;
	for (int c = 0; c < layout->ncubes; c++)
	{
		const SiftPreaggCubeDesc *cd = &layout->cube[c];
		int			uncovered = 0;
		bool		decided_ok = true;

		if (q->want_kind >= 0 && (cd->flags & SIFT_PCUBE_KIND) != (uint8) q->want_kind)
			continue;
		if (q->cube_ok != NULL && !q->cube_ok(cd, q->cube_arg))
			continue;
		if (all_pass)
			return true;
		if (sift_preagg_cube_covers_preds(cd, o, q->schema, q->preds, q->npred,
										  q->implied, q->psets, &uncovered, &decided_ok))
		{
			if (q->reject_all_uncovered_without_zones && !have_decided && !have_zones &&
				uncovered == q->npred)
				continue;
			return true;
		}
	}
	return false;
}
