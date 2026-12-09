#include "postgres.h"

#include "access/genam.h"
#include "pgstat.h"
#include "core/horizon.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/proj/overlay.h"

static int
by_gen(const void *a, const void *b)
{
	uint64      x = (*(const SiftPartDesc *const *) a)->part_gen;
	uint64      y = (*(const SiftPartDesc *const *) b)->part_gen;

	return (x > y) - (x < y);
}

SiftPreaggVisibleParts
sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap, const SiftPlanSnapshot *plan)
{
	const SiftAggProjHost host = {.heap = heap != base ? heap : NULL,.rel = base,.snap = snap};
	const SiftAggBaseParts parts = sift_agg_host_base(&host, plan, SIFT_PROJ_AGG);
	SiftPreaggVisibleParts result = {.nparts = parts.n,.clean = palloc_array(const SiftPartDesc *, Max(parts.n, 1))};

	for (int i = 0; i < parts.n; i++)
		if (parts.part[i].level > 0 && parts.vis[i] == SPV_CLEAN && parts.cd_bloom[i] == 0 &&
			!sift_proj_part_meets_pend(&parts.part[i], parts.seg_pdel[parts.part_seg[i]]))
			result.clean[result.nclean++] = &parts.part[i];
	qsort(result.clean, result.nclean, sizeof(*result.clean), by_gen);
	return result;
}

bool
sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, bool allow_partial)
{
	Relation    derived;
	SiftDerivedBase binding;
	SiftDerivedLinkHeader identity;
	SiftColMetaPageData meta;
	bool        guarded;

	derived = try_index_open(indexoid, AccessShareLock);
	if (derived == NULL)
		return false;
	if (!derived->rd_index->indisvalid || sift_derived_kind(derived->rd_rel->relam) != SIFT_AM_PREAGG ||
		sift_derived_base_oid(heap, indexoid) != RelationGetRelid(base) ||
		(!allow_partial && RelationGetIndexPredicate(derived) != NIL))
	{
		index_close(derived, AccessShareLock);
		return false;
	}
	binding = sift_derived_bound(heap, derived, base);
	identity = sift_derived_identity(&binding, derived);
	guarded = sift_horizon_read_guard(derived);
	meta = sift_col_meta_read(derived);
	sift_derived_ledger_read(derived, &meta, &stored->ledger, false);
	if (stored->ledger.header.derived_state != SIFT_DERIVED_READY || !sift_derived_same_base(&identity, &stored->ledger.header))
	{
		sift_horizon_read_unguard(derived, guarded);
		index_close(derived, AccessShareLock);
		return false;
	}
	stored->index = derived;
	stored->granularity = sift_preagg_index_granularity(derived);
	stored->guarded = guarded;
	return true;
}

void
sift_preagg_stored_close(SiftPreaggStored *stored)
{
	if (stored->index != NULL)
	{
		sift_horizon_read_unguard(stored->index, stored->guarded);
		index_close(stored->index, AccessShareLock);
	}
}

const SiftDerivedRecord *
sift_preagg_stored_part(const SiftPreaggStored *stored, const SiftPartDesc *desc)
{
	const SiftDerivedRecord *record = sift_derived_record(&stored->ledger, desc->part_gen);

	return record != NULL && record->link.derived_gen != 0 &&
		record->link.src_dv_gen == (desc->dv_blk == InvalidBlockNumber ? 0 : desc->dv_gen) &&
		record->link.src_ndead == desc->ndead ? record : NULL;
}

void
sift_preagg_stored_scan(SiftPreaggStored *stored)
{
	if (!stored->scanned)
	{
		pgstat_count_index_scan(stored->index);
		stored->scanned = true;
	}
}
