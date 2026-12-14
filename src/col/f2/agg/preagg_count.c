#include "postgres.h"

#include "agg/group/int.h"
#include "col/f2/agg/preagg.h"
#include "col/granule/granule.h"

bool
sift_agg_preagg_count(const SiftAggSpec *spec, SiftAggGroup *group, const SiftF2GranOffer *o)
{
	const uint32 total = o->gd->nrows;
	uint32		count = total;

	if (spec->nkeys != 0 || spec->naggs != 1 || spec->agg[0].kind != SAGG_COUNT_STAR || spec->agg[0].fclause != 0 || spec->vqual != NIL ||
		spec->ext != NULL || o->vis != SIFT_GVIS_SETTLED || o->dead != NULL || o->pend_hit || o->patch != NULL)
		return false;
	if (o->npreds > 1)
		return false;
	if (o->npreds == 1 && !o->decided[0])
	{
		const SiftZone *zone = o->zones[0];
		const SiftColOp op = o->preds[0].op;

		if (zone == NULL || o->exceptions[0] || (op != SIFT_COLOP_ISNULL && op != SIFT_COLOP_NOTNULL))
			return false;
		count = op == SIFT_COLOP_ISNULL ? zone->nnull : total - zone->nnull;
	}
	if (count > 0 || !spec->constant_groups)
		sift_agg_group_merge_cells(group, NULL, &(AggAcc) {.n = count}, 1);
	return true;
}
