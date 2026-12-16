/*
 * col/f2/lookup/impact.c - shared snapshot-bound, journal-aware lookup dirty-impact planner.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "storage/lmgr.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/impact.h"
#include "col/f2/preagg/stats_test.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/steps.h"

static inline void
mark_bit(uint64 *bits, uint32 g)
{
	if (bits != NULL)
		bits[g / 64] |= UINT64_C(1) << (g % 64);
}

static void
mark_range(uint64 *bits, uint32 start, uint32 count)
{
	if (bits == NULL)
		return;
	for (uint32 g = start; g < start + count; g++)
		bits[g / 64] |= UINT64_C(1) << (g % 64);
}

void
sift_lookup_planner_open(Relation index, const SiftListLookupSource *source,
						 bool read_only, SiftLookupPlanner *planner)
{
	memset(planner, 0, sizeof(*planner));
	if (source == NULL || source->decl == NULL)
		return;
	planner->view = sift_derived_list_prepare_on(source, true);
	if (planner->view.status != SIFT_LOOKUP_OK || planner->view.snapshot == NULL)
	{
		sift_derived_list_view_end(&planner->view);
		return;
	}
	planner->view.cx = CurrentMemoryContext;
	planner->verdict = sift_preagg_verdict(index);
	planner->ready = true;
	planner->owns_locks = read_only && planner->view.probe != NULL;
}

void
sift_lookup_planner_close(SiftLookupPlanner *planner)
{
	Oid			entity_rel = InvalidOid;
	Oid			entity_jrnl = InvalidOid;
	Oid			lookup_rel = InvalidOid;
	Oid			lookup_jrnl = InvalidOid;
	Oid			entity_idx = InvalidOid;
	bool		unlock = false;

	if (planner == NULL)
		return;
	if (planner->owns_locks)
	{
		entity_rel = planner->view.header.entity_relid;
		entity_jrnl = planner->view.header.entity_jrnl_oid;
		lookup_rel = planner->view.header.lookup_relid;
		lookup_jrnl = planner->view.header.lookup_jrnl_oid;
		entity_idx = planner->view.stamps.entity;
		unlock = true;
	}
	sift_derived_list_view_end(&planner->view);
	if (unlock)
	{
		if (OidIsValid(entity_idx))
			UnlockRelationOid(entity_idx, AccessShareLock);
		if (OidIsValid(lookup_jrnl))
			UnlockRelationOid(lookup_jrnl, AccessShareLock);
		if (OidIsValid(lookup_rel))
			UnlockRelationOid(lookup_rel, AccessShareLock);
		if (OidIsValid(entity_jrnl))
			UnlockRelationOid(entity_jrnl, AccessShareLock);
		if (OidIsValid(entity_rel))
			UnlockRelationOid(entity_rel, AccessShareLock);
	}
	memset(planner, 0, sizeof(*planner));
}

static SiftDerivedListCache *
ensure_cache(const SiftPreaggIndexSpec *spec, SiftDerivedListBuildView *view)
{
	return sift_derived_list_view_cache(&spec->lookup, spec->plan.ncols, view);
}

static bool
base_part_pruned(const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				 const SiftDerivedSourcePart *source, const SiftDerivedLedger *ledger,
				 SiftDerivedListBuildView *view, bool *any_journal_moved)
{
	MemoryContext pcx;
	MemoryContext saved;
	SiftDerivedListCache *cache;
	SiftDerivedListHdr hdr;
	const SiftLookupDirtyView *dirty;
	SiftPart   *bpart;
	const SiftColRemap *remap;
	int			fk_phys;
	bool		pruned = false;

	*any_journal_moved = false;
	if (base == NULL || !ledger->lookup_certified || view == NULL || view->snapshot == NULL || view->cache_failed)
		return false;
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup impact base prune");
	saved = MemoryContextSwitchTo(pcx);
	cache = ensure_cache(spec, view);
	if (cache != NULL)
	{
		hdr = cache->h;
		hdr.entity_stamp = ledger->certified_lookup[0];
		hdr.lookup_stamp = ledger->certified_lookup[1];
		dirty = sift_derived_list_dirty_view(cache, &hdr);
		if (dirty != NULL)
		{
			*any_journal_moved = !dirty->entity_unchanged || !dirty->lookup_unchanged;
			if (dirty->lookup_unchanged && dirty->entity_exact && !dirty->entity_unkeyed_add)
			{
				if (dirty->entity_ids.n == 0)
					pruned = true;
				else
				{
					bpart = sift_part_open_desc(base->rel, &source->part, source->part_id);
					remap = base->store->host->build_col_remap != NULL ?
						base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) : NULL;
					fk_phys = remap != NULL ? remap->phys[cache->r.fk] : cache->r.fk;
					pruned = sift_deps_base_part_pruned(base->rel, bpart, fk_phys, dirty);
				}
			}
		}
	}
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(pcx);
	return pruned;
}

typedef struct PlanPayloadEntry
{
	uint64		payload_id;
	SiftPart   *part;
	SiftDerivedListPart *dlp;
	SiftConnStamp base_entity_stamp;
	SiftConnStamp base_lookup_stamp;
	bool		view_ok;
	bool		rdep_ready;
	bool		rdep_ok;
	SiftConnStamp rdep_entity_stamp;
	SiftConnStamp rdep_lookup_stamp;
	uint8	   *rdep_dirty_bm;
	uint32		rdep_nchanged;
} PlanPayloadEntry;

static PlanPayloadEntry *
plan_payload_get(HTAB *payloads, MemoryContext plan_cx, Relation index,
				 const SiftDerivedRecord *rec, uint64 payload_id,
				 const SiftDerivedListBuildView *view)
{
	bool		found = false;
	PlanPayloadEntry *e = hash_search(payloads, &payload_id, HASH_ENTER, &found);

	if (!found)
	{
		MemoryContext saved = MemoryContextSwitchTo(plan_cx);

		memset((char *) e + sizeof(e->payload_id), 0, sizeof(*e) - sizeof(e->payload_id));
		e->part = sift_part_open_desc(index, &rec->part, SIFT_DERIVED_PART_ID);
		e->dlp = sift_derived_list_open_plan(index, e->part);
		if (e->dlp == NULL)
			SIFT_CORRUPT(index, "A lookup preaggregate part has no list header.");
		e->base_entity_stamp = e->dlp->hdr.entity_stamp;
		e->base_lookup_stamp = e->dlp->hdr.lookup_stamp;
		e->view_ok = sift_derived_list_matches_view(e->dlp, view);
		MemoryContextSwitchTo(saved);
	}
	return e;
}

static bool
plan_payload_range(PlanPayloadEntry *e, MemoryContext plan_cx,
				   const SiftDerivedPayloadRange *range, uint32 span,
				   SiftDerivedListCache *cache, bool stop_on_first_dirty,
				   bool note_stats, uint64 *dirty_bits, SiftLookupPartImpact *impact)
{
	const SiftLookupDirtyView *dirty;
	const uint32 phys_ng = e->part->hdr.ngranules;
	const uint32 check_len = range->len > 0 ? range->len : phys_ng;

	if ((uint64) range->physical_start + check_len > phys_ng)
	{
		impact->dirty_granules += span;
		impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
		mark_range(dirty_bits, range->logical_start, span);
		return stop_on_first_dirty;
	}
	sift_derived_list_load_deps(e->dlp);
	if (e->dlp->deps_v2_hdr != NULL && (e->dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
	{
		if (note_stats)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, check_len);
		return false;
	}
	dirty = sift_derived_list_dirty_view(cache, &e->dlp->hdr);
	if (!e->rdep_ready ||
		memcmp(&e->rdep_entity_stamp, &e->dlp->hdr.entity_stamp, sizeof(SiftConnStamp)) != 0 ||
		memcmp(&e->rdep_lookup_stamp, &e->dlp->hdr.lookup_stamp, sizeof(SiftConnStamp)) != 0)
	{
		MemoryContext saved = MemoryContextSwitchTo(plan_cx);

		if (e->rdep_dirty_bm != NULL)
		{
			pfree(e->rdep_dirty_bm);
			e->rdep_dirty_bm = NULL;
		}
		e->rdep_nchanged = 0;
		e->rdep_ok = sift_lookup_rdep_dirty_granules(e->dlp, phys_ng, dirty,
													 &e->rdep_dirty_bm, &e->rdep_nchanged);
		e->rdep_entity_stamp = e->dlp->hdr.entity_stamp;
		e->rdep_lookup_stamp = e->dlp->hdr.lookup_stamp;
		e->rdep_ready = true;
		MemoryContextSwitchTo(saved);
	}
	if (e->rdep_ok && e->rdep_nchanged == 0)
	{
		if (note_stats)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, check_len);
		return false;
	}
	for (uint32 k = 0; k < check_len; k++)
	{
		const uint32 pslot = range->physical_start + k;
		const uint32 lgran = range->logical_start + k;
		bool		route_changed = false;
		bool		dep;
		bool		unchanged;

		if (e->rdep_ok && (e->rdep_dirty_bm[pslot >> 3] & (1U << (pslot & 7))) == 0)
		{
			if (note_stats)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
			continue;
		}
		dep = sift_derived_list_granule_dependent(e->dlp, pslot);
		unchanged = !dep || sift_derived_list_refs_match(e->dlp, pslot, cache, &route_changed);
		MemoryContextReset(cache->scratch_cx);
		if (unchanged && !route_changed)
		{
			if (note_stats)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
			continue;
		}
		impact->dirty_granules++;
		mark_bit(dirty_bits, lgran);
		if (unchanged && route_changed)
		{
			impact->route_only_granules++;
			impact->kinds |= SIFT_LOOKUP_IMPACT_ROUTE_ONLY;
		}
		else if (dirty == NULL)
			impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
		else
		{
			if (!dirty->entity_unchanged)
				impact->kinds |= SIFT_LOOKUP_IMPACT_ENTITY;
			if (!dirty->lookup_unchanged)
				impact->kinds |= SIFT_LOOKUP_IMPACT_MAPPING;
			if (dirty->entity_unchanged && dirty->lookup_unchanged)
				impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
		}
		if (stop_on_first_dirty)
			return true;
	}
	return false;
}

bool
sift_lookup_plan_part(Relation index, const SiftDerivedBase *base,
					  const SiftPreaggIndexSpec *spec,
					  const SiftDerivedSourcePart *source,
					  const SiftDerivedLedger *ledger,
					  SiftDerivedListBuildView *view,
					  struct SiftJournalVerdict *verdict,
					  bool stop_on_first_dirty,
					  bool note_stats,
					  uint64 *dirty_bits,
					  SiftLookupPartImpact *impact)
{
	const uint64 gen = source->part.part_gen;
	const uint32 ng_total = Max(source->part.ngranules, 1U);
	uint32		covered = 0;
	SiftDerivedRangeIter it;
	MemoryContext plan_cx = NULL;
	HTAB	   *payloads = NULL;
	bool		any_moved = false;
	bool		all_stamps_current = true;
	bool		pruned;
	bool		bail = false;

	sift_phase_visit(sift_resource_id(col_lookup_deps, lookup_plan_part_visits, count));
	memset(impact, 0, sizeof(*impact));
	impact->ngranules = ng_total;
	if (ledger == NULL || view == NULL || view->snapshot == NULL)
	{
		impact->dirty_granules = ng_total;
		impact->kinds = SIFT_LOOKUP_IMPACT_FULL;
		mark_range(dirty_bits, 0, ng_total);
		return false;
	}
	pruned = base_part_pruned(base, spec, source, ledger, view, &any_moved);
	sift_derived_range_iter_init(&it, ledger, gen);
	{
		SIFT_LINEAR_WALK(range_w, ng_total);

		while (sift_derived_range_iter_next(&it))
		{
			SIFT_WALK_STEP(range_w);
		const SiftDerivedRecord *rec = &it.record;
		const SiftDerivedPayloadRange range = it.range;
		const uint32 span = Max(range.len, 1U);
		PlanPayloadEntry *e;

		if (range.logical_start != covered || !range.payload_id)
		{
			impact->dirty_granules += ng_total - covered;
			impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
			mark_range(dirty_bits, covered, ng_total - covered);
			bail = true;
			break;
		}
		if (pruned)
		{
			if (note_stats)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, span);
			covered += span;
			continue;
		}
		if (plan_cx == NULL)
		{
			HASHCTL		ctl;

			plan_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup impact plan");
			ctl = (HASHCTL) {.keysize = sizeof(uint64), .entrysize = sizeof(PlanPayloadEntry), .hcxt = plan_cx};
			payloads = hash_create("sift lookup impact payloads", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		}
		e = plan_payload_get(payloads, plan_cx, index, rec, range.payload_id, view);
		e->dlp->hdr.entity_stamp = e->base_entity_stamp;
		e->dlp->hdr.lookup_stamp = e->base_lookup_stamp;
		sift_derived_apply_lookup_cert(ledger, rec, &e->dlp->hdr.entity_stamp, &e->dlp->hdr.lookup_stamp);
		if (!e->view_ok)
		{
			all_stamps_current = false;
			impact->dirty_granules += span;
			impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
			mark_range(dirty_bits, covered, span);
			bail = stop_on_first_dirty;
		}
		else if (verdict != NULL && sift_derived_list_stamps_current(verdict, e->dlp, view->snapshot))
		{
			/* Stamps match: all granules in this record are clean. */
		}
		else
		{
			SiftDerivedListCache *cache = ensure_cache(spec, view);

			all_stamps_current = false;
			if (cache == NULL)
			{
				impact->dirty_granules += span;
				impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
				mark_range(dirty_bits, covered, span);
				bail = stop_on_first_dirty;
			}
			else
				bail = plan_payload_range(e, plan_cx, &range, span, cache,
										  stop_on_first_dirty, note_stats, dirty_bits, impact);
		}
		if (bail)
			break;
		covered += span;
		}
	}
	if (plan_cx != NULL)
		MemoryContextDelete(plan_cx);
	if (bail)
		return false;
	if (covered != source->part.ngranules)
	{
		if (covered < ng_total)
		{
			impact->dirty_granules += ng_total - covered;
			mark_range(dirty_bits, covered, ng_total - covered);
		}
		impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
		return false;
	}
	impact->base_pruned = pruned;
	impact->stamps_current = !pruned && all_stamps_current;
	if (impact->dirty_granules == 0)
	{
		if (!impact->stamps_current && (any_moved || !pruned))
			impact->kinds |= SIFT_LOOKUP_IMPACT_UNUSED;
		impact->reusable = true;
		return true;
	}
	return false;
}

const char *
sift_lookup_impact_label(uint32 kinds)
{
	const bool	ent = (kinds & SIFT_LOOKUP_IMPACT_ENTITY) != 0;
	const bool	map = (kinds & SIFT_LOOKUP_IMPACT_MAPPING) != 0;
	const bool	route = (kinds & SIFT_LOOKUP_IMPACT_ROUTE_ONLY) != 0;

	if (ent && map)
		return "entity+mapping";
	if (ent)
		return "entity";
	if (map)
		return "mapping";
	if (route)
		return "route-only";
	if (kinds & SIFT_LOOKUP_IMPACT_UNUSED)
		return "unused";
	return "lookup";
}
