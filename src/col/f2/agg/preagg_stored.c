#include "postgres.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/slab_view.h"

void
sift_agg_preagg_attach(SiftAggPreagg *pa, Relation heap, Relation base)
{
	if (pa != NULL && OidIsValid(pa->spec->derived_preagg) &&
		sift_preagg_stored_open(&pa->stored, heap, base, pa->spec->derived_preagg, pa->spec->fact_quals))
		pa->base = base;
}

void
sift_agg_preagg_close_stored(SiftAggPreagg *pa)
{
	sift_preagg_stored_close(&pa->stored);
}

static bool
fold_derived(SiftAggPreagg *pa, const SiftDerivedRecord *record, const SiftF2GranOffer *offer, uint32 g)
{
	PartBind   *pb = &pa->pb;
	SiftF2GranOffer bound = *offer;
	SiftPreaggGran gran;
	MemoryContext old;
	bool        done;

	bound.phys = NULL;
	if (pa->spec->derived_quals_implied)
		bound.npreds = 0;
	if ((!pb->bound || !pb->derived || pb->gen != offer->desc->part_gen ||
		 (record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD)) && !sift_agg_preagg_bind_part(pa, &bound, record))
		return false;
	if (!pb->usable || !sift_agg_preagg_preds_answerable(pb, &bound))
		return false;
	MemoryContextReset(pa->gcx);
	old = MemoryContextSwitchTo(pa->gcx);
	sift_preagg_gran_read(pb->rel, pb->pp, pb->cube, g, &gran);
	done = gran.ncells > 0 && sift_agg_preagg_fold_cells(pa, pb, &bound, &gran);
	MemoryContextSwitchTo(old);
	if (done)
	{
		sift_preagg_stored_scan(&pa->stored);
		pa->stats->derived_preagg_used = true;
	}
	return done;
}

static bool
tracked_part_visible(SiftAggPreagg *pa, const SiftPartDesc *desc)
{
	MemoryContext old;
	const SiftPart *part;
	bool        visible;

	if (!FullTransactionIdIsValid(pa->vet->heard_xmin))
		return false;
	MemoryContextReset(pa->gcx);
	old = MemoryContextSwitchTo(pa->gcx);
	part = sift_part_open_desc(pa->base, desc, SIFT_PART_ID_ANY);
	visible = sift_part_inserts_visible(pa->base, part, pa->vet->snap);
	MemoryContextSwitchTo(old);
	return visible;
}

bool
sift_agg_preagg_try_part(SiftAggPreagg *pa, const SiftPartDesc *part, const SiftColSchema *schema, bool visible)
{
	const SiftDerivedRecord *record;
	SiftF2GranOffer offer;

	if (pa == NULL || pa->stored.index == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE ||
		(pa->nquals > 0 && !pa->spec->derived_quals_implied) || !sift_agg_group_takes_cells(pa->group))
		return false;
	record = sift_preagg_stored_part(&pa->stored, part);
	if (record == NULL || (!visible && !tracked_part_visible(pa, part)))
		return false;
	offer = (SiftF2GranOffer) {.rel = pa->base,.desc = part,.schema = schema};
	if (!fold_derived(pa, record, &offer, 0))
		return false;
	pa->stats->grans_preagg += part->ngranules;
	return true;
}

bool
sift_agg_preagg_try_stored(SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	const SiftDerivedRecord *record;

	if (pa->stored.index == NULL || o->pend_hit || o->patch != NULL ||
		o->vis == SIFT_GVIS_PER_ROW ||
		(pa->stored.ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS && o->desc->dv_blk != InvalidBlockNumber &&
		 (!(o->desc->flags & SIFT_PART_FLAG_DV_SETTLED) || o->snap == NULL ||
		  sift_vis_part_class(o->desc, false, sift_vis_snap_xmin(o->snap)) > SIFT_VIS_PART_SETTLED_DV)) ||
		!sift_agg_preagg_granule_visible(pa, o) ||
		(pa->stored.granularity != SIFT_PREAGG_GRANULE && o->part->hdr.ngranules != 1))
		return false;
	record = sift_preagg_stored_granule(&pa->stored, o);
	return record != NULL && fold_derived(pa, record, o, sift_preagg_stored_slot(record, o->g));
}


static int
global_members(const SiftDerivedLedger *ledger)
{
	int         count = 0;

	for (int i = 0; i < ledger->n; i++)
		count += (ledger->records[i].link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	return count;
}

static bool
fold_global(SiftAggPreagg *pa, const SiftPreaggVisibleParts *parts, const SiftColSchema *schema, uint64 *skip, int *nskip)
{
	const SiftDerivedRecord *global = sift_derived_record(&pa->stored.ledger, SIFT_DERIVED_GLOBAL_GEN);
	uint64      ng = 0;
	int         n = 0;

	if (global == NULL || parts->nparts - global_members(&pa->stored.ledger) > 2)
		return false;
	for (int i = 0; i < parts->nclean; i++)
	{
		const SiftPartDesc *desc = parts->clean[i];
		const SiftDerivedRecord *r = sift_preagg_stored_part(&pa->stored, desc);

		if (r == NULL || !(r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER))
			continue;
		skip[n++] = desc->part_gen;
		ng += desc->ngranules;
	}
	if (n != global_members(&pa->stored.ledger) ||
		!fold_derived(pa, global, &(SiftF2GranOffer) {.rel = pa->base,.desc = &global->part,.schema = schema}, 0))
		return false;
	pa->stats->grans_preagg += ng;
	pa->stats->global_rollups_used++;
	pa->stats->unmerged_delta_parts += parts->nparts - n;
	*nskip = n;
	return true;
}

const SiftPlanSnapshot *
sift_agg_preagg_cover(SiftAggPreagg *pa, Relation heap, Relation base, Snapshot snap,
					   const uint64 **skip, int *nskip)
{
	const SiftPlanSnapshot *plan;
	SiftF2Store *store;
	SiftPreaggVisibleParts parts;
	uint64     *skipped;

	if (pa == NULL || pa->stored.index == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE || *nskip != 0 ||
		(pa->nquals > 0 && !pa->spec->derived_quals_implied) || IsolationIsSerializable() || snap->snapshot_type != SNAPSHOT_MVCC ||
		(heap != base && !pa->spec->derived_quals_implied && pa->stored.granularity != SIFT_PREAGG_GLOBAL) ||
		!sift_agg_group_takes_cells(pa->group))
		return NULL;
	if (!RecoveryInProgress() && sift_stage_has_pending(base))
		sift_stage_flush(base);
	if (sift_stage_has_pending(base))
		return NULL;
	plan = sift_plan_cache_get(base, CurrentMemoryContext);
	store = sift_f2_store_open(base);
	if (heap == base)
		plan = sift_f2_slab_view(base, store, plan, CurrentMemoryContext);
	parts = sift_agg_preagg_visible_parts(heap, base, snap, plan, pa->stored.att_bloom);
	skipped = palloc_array(uint64, Max(parts.nclean, 1));
	if (pa->stored.granularity == SIFT_PREAGG_GLOBAL && fold_global(pa, &parts, store->schema, skipped, nskip))
	{
		*skip = skipped;
		return plan;
	}
	if (pa->nquals == 0 || pa->spec->derived_quals_implied)
		for (int i = 0; i < parts.nclean; i++)
			if (sift_agg_preagg_try_part(pa, parts.clean[i], store->schema, true))
				skipped[(*nskip)++] = parts.clean[i]->part_gen;
	if (*nskip == 0)
		return NULL;
	*skip = skipped;
	return plan;
}
