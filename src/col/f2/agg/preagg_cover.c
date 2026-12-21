#include "postgres.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/derived/coverage.h"
#include "col/f2/scope/route.h"
#include "col/f2/slab_view.h"
#include "core/catalog.h"
#include "core/horizon.h"
#include "core/maint/sched.h"
#include "table/f2/col_delta/col_delta.h"

const SiftPlanSnapshot *
sift_preagg_cover_parts(Relation heap, Relation base, Snapshot snap, const struct SiftScopeRouter *router, List *stored,
						const uint64 **skip_out, int *nskip_out,
						SiftPreaggPartFoldFn fold_fn, void *arg)
{
	bool		has_part_stored = false;
	const SiftPlanSnapshot *plan = NULL;
	SiftPreaggVisibleParts vp;
	const SiftColSchema *schema;
	uint64	   *skipped;
	int			nskip = 0;
	MemoryContext scratch;

	*skip_out = NULL;
	*nskip_out = 0;
	if (stored == NIL || IsolationIsSerializable() || snap->snapshot_type != SNAPSHOT_MVCC)
		return NULL;
	foreach_ptr(SiftPreaggStored, s, stored)
		has_part_stored |= !s->rejected && s->granularity == SIFT_PREAGG_PART;
	if (!has_part_stored)
		return NULL;
	if (!RecoveryInProgress() && sift_stage_has_pending(base))
		sift_stage_flush(base);
	if (sift_stage_has_pending(base))
		return NULL;
	plan = sift_plan_cache_get(base, CurrentMemoryContext);
	if (heap == base)
		plan = sift_f2_slab_view(base, sift_f2_store_open(base), plan, CurrentMemoryContext);
	vp = sift_agg_preagg_visible_parts(heap, base, snap, &plan, 0);
	if (vp.nclean == 0 || plan == NULL)
		return NULL;
	schema = heap == base ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;
	skipped = palloc_array(uint64, vp.nclean);
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg whole part");
	for (int i = 0; i < vp.nclean; i++)
	{
		const SiftPartDesc *desc = vp.clean[i];
		const uint64 part_cd = vp.cd_bloom[i];
		SiftColDeltaGranMap cd_filter = {.attnum_bloom = part_cd};
		bool		has_rec = false;
		MemoryContext old;
		const SiftPart *part;
		SiftF2GranOffer offer;

		if (router != NULL && !sift_scope_router_wants_part(router, desc->part_gen))
			continue;
		foreach_ptr(SiftPreaggStored, s, stored)
		{
			const SiftDerivedRecord *rec;
			SiftPreaggRecordUnit unit;

			if (s->rejected || s->granularity != SIFT_PREAGG_PART || (part_cd & s->att_bloom) != 0)
				continue;
			rec = sift_preagg_stored_part(s, desc);
			unit = sift_preagg_record_unit(s, rec, desc);
			if (unit == SIFT_PREAGG_UNIT_WHOLE_PART || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN)
			{
				has_rec = true;
				break;
			}
		}
		if (!has_rec)
			continue;
		MemoryContextReset(scratch);
		old = MemoryContextSwitchTo(scratch);
		part = sift_f2_view_part_open(base, heap == base ? sift_f2_store_open(base) : NULL, desc, SIFT_PART_ID_ANY);
		MemoryContextSwitchTo(old);
		offer = (SiftF2GranOffer) {.rel = base,.part = part,.desc = desc,.schema = schema,
			.g = 0,.gd = NULL,.dead = NULL,.patch = part_cd != 0 ? &cd_filter : NULL,
			.snap = snap,.vis = SIFT_GVIS_SETTLED};
		if (fold_fn(arg, &offer))
			skipped[nskip++] = desc->part_gen;
	}
	MemoryContextDelete(scratch);
	if (nskip == 0)
		return NULL;
	*skip_out = skipped;
	*nskip_out = nskip;
	return plan;
}
