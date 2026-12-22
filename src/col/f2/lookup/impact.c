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
verify_first_payload_identity(Relation index, const SiftDerivedLedger *ledger,
							  const SiftDerivedListBuildView *view,
							  SiftPlanBudget *budget)
{
	SiftDerivedRecord item;
	MemoryContext cx, saved;
	bool		ok = false;

	for (int i = 0; i < ledger->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(ledger, i, &item);

		if (sift_derived_is_synthetic_gen(r->link.src_gen) || r->link.derived_gen == 0)
			continue;
		cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup cert check");
		saved = MemoryContextSwitchTo(cx);
		{
			SiftPart   *part = sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID);
			SiftDerivedListPart *dlp = sift_derived_list_open_plan(index, part);

			(void) sift_plan_budget_charge(budget, BLCKSZ);
			if (dlp != NULL)
				ok = sift_derived_list_matches_view(dlp, view) &&
					RelFileLocatorEquals(dlp->hdr.entity_rel_loc, view->header.entity_rel_loc) &&
					RelFileLocatorEquals(dlp->hdr.entity_jrnl_loc, view->header.entity_jrnl_loc) &&
					RelFileLocatorEquals(dlp->hdr.lookup_rel_loc, view->header.lookup_rel_loc) &&
					RelFileLocatorEquals(dlp->hdr.lookup_jrnl_loc, view->header.lookup_jrnl_loc);
		}
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return ok;
	}
	return false;
}

void
sift_lookup_plan_ctx_init(SiftLookupPlanCtx *lctx, Relation index,
						  const SiftPreaggIndexSpec *spec,
						  const SiftDerivedLedger *ledger,
						  SiftDerivedListBuildView *view,
						  struct SiftJournalVerdict *verdict,
						  MemoryContext cx,
						  SiftPlanBudget *budget)
{
	memset(lctx, 0, sizeof(*lctx));
	lctx->budget = budget;
	if (ledger == NULL || view == NULL || view->snapshot == NULL)
		return;
	if (!ledger->lookup_certified)
	{
		lctx->route = sift_lookup_route_open(index, ledger, view, cx, budget);
		return;
	}
	{
		SiftDerivedListPart synth = sift_derived_list_stamp_part(&view->header, index, view->where,
																 &ledger->certified_lookup[0],
																 &ledger->certified_lookup[1]);

		if (verdict != NULL &&
			sift_derived_list_stamps_current(verdict, &synth, view->snapshot) &&
			verify_first_payload_identity(index, ledger, view, budget))
		{
			lctx->cert_all_clean = true;
			return;
		}
		lctx->route = sift_lookup_route_open(index, ledger, view, cx, budget);
		if (spec != NULL)
		{
			int			fk = -1;
			const SiftLookupDirtyView *dirty = sift_derived_list_dirty_view_for_view(
				&spec->lookup, spec->plan.ncols, view, &synth.hdr, &fk, cx);

			if (dirty != NULL)
			{
				lctx->cert_dirty = dirty;
				lctx->cert_fk = fk;
				lctx->cert_any_moved = !dirty->entity_unchanged || !dirty->lookup_unchanged;
				if (lctx->route != NULL)
					lctx->cert_affected_bm = sift_lookup_route_affected(lctx->route, dirty, budget,
																		&lctx->cert_route_exact);
				lctx->cert_dirty_ready = true;
			}
		}
	}
}

void
sift_lookup_plan_ctx_end(SiftLookupPlanCtx *lctx)
{
	if (lctx == NULL)
		return;
	sift_lookup_route_close(lctx->route);
	memset(lctx, 0, sizeof(*lctx));
}

static bool
base_part_pruned(const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				 const SiftDerivedSourcePart *source, const SiftDerivedLedger *ledger,
				 SiftDerivedListBuildView *view, const SiftLookupPlanCtx *lctx,
				 SiftPlanBudget *budget, bool *any_journal_moved)
{
	MemoryContext pcx;
	MemoryContext saved;
	SiftDerivedListHdr hdr;
	const SiftLookupDirtyView *dirty;
	SiftPart   *bpart;
	const SiftColRemap *remap;
	int			fk = -1;
	int			fk_phys;
	bool		pruned = false;

	*any_journal_moved = false;
	if (base == NULL || !ledger->lookup_certified || view == NULL || view->snapshot == NULL || view->cache_failed)
		return false;
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup impact base prune");
	saved = MemoryContextSwitchTo(pcx);
	if (lctx != NULL && lctx->cert_dirty != NULL && lctx->cert_fk >= 0)
	{
		dirty = lctx->cert_dirty;
		fk = lctx->cert_fk;
	}
	else
	{
		hdr = view->header;
		hdr.entity_stamp = ledger->certified_lookup[0];
		hdr.lookup_stamp = ledger->certified_lookup[1];
		dirty = sift_derived_list_dirty_view_for_view(&spec->lookup, spec->plan.ncols, view, &hdr, &fk, pcx);
	}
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
					fk_phys = remap != NULL ? remap->phys[fk] : fk;
					(void) sift_plan_budget_charge(budget, BLCKSZ);
					pruned = sift_deps_base_part_pruned(base->rel, bpart, fk_phys, dirty);
				}
			}
		}
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(pcx);
	return pruned;
}

typedef struct PlanPayloadSummary
{
	uint64		payload_id;
	uint32		phys_ng;
	bool		view_ok;
	bool		bypass_only;
	bool		rdep_ready;
	bool		rdep_ok;
	SiftConnStamp base_entity_stamp;
	SiftConnStamp base_lookup_stamp;
	SiftConnStamp rdep_entity_stamp;
	SiftConnStamp rdep_lookup_stamp;
	uint8	   *rdep_dirty_bm;
	uint32		rdep_nchanged;
} PlanPayloadSummary;

static bool
range_has_rdep_hit(const PlanPayloadSummary *e, uint32 phys_start, uint32 check_len)
{
	if (!e->rdep_ok)
		return true;
	if (e->rdep_nchanged == 0)
		return false;
	for (uint32 k = 0; k < check_len; k++)
	{
		uint32		pslot = phys_start + k;

		if ((e->rdep_dirty_bm[pslot >> 3] & (1U << (pslot & 7))) != 0)
			return true;
	}
	return false;
}

static bool
plan_payload_range(PlanPayloadSummary *e, SiftDerivedListPart *dlp, MemoryContext plan_cx,
				   const SiftDerivedPayloadRange *range, uint32 span,
				   SiftDerivedListCache *cache, SiftPlanBudget *budget,
				   bool stop_on_first_dirty, bool note_stats,
				   uint64 *dirty_bits, SiftLookupPartImpact *impact)
{
	const SiftLookupDirtyView *dirty;
	const uint32 phys_ng = e->phys_ng;
	const uint32 check_len = range->len > 0 ? range->len : phys_ng;

	if ((uint64) range->physical_start + check_len > phys_ng)
	{
		impact->dirty_granules += span;
		impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
		mark_range(dirty_bits, range->logical_start, span);
		return stop_on_first_dirty;
	}
	dirty = sift_derived_list_dirty_view(cache, &dlp->hdr);
	if (!e->rdep_ready ||
		memcmp(&e->rdep_entity_stamp, &dlp->hdr.entity_stamp, sizeof(SiftConnStamp)) != 0 ||
		memcmp(&e->rdep_lookup_stamp, &dlp->hdr.lookup_stamp, sizeof(SiftConnStamp)) != 0)
	{
		MemoryContext saved;

		sift_derived_list_load_deps(dlp);
		(void) sift_plan_budget_charge(budget, dlp->deps_v2_len > 0 ? dlp->deps_v2_len : BLCKSZ);
		if (dlp->deps_v2_hdr != NULL && (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
		{
			e->bypass_only = true;
			e->rdep_ready = true;
			e->rdep_ok = true;
			e->rdep_nchanged = 0;
			e->rdep_entity_stamp = dlp->hdr.entity_stamp;
			e->rdep_lookup_stamp = dlp->hdr.lookup_stamp;
			if (note_stats)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, check_len);
			return false;
		}
		saved = MemoryContextSwitchTo(plan_cx);
		if (e->rdep_dirty_bm != NULL)
		{
			pfree(e->rdep_dirty_bm);
			e->rdep_dirty_bm = NULL;
		}
		e->rdep_nchanged = 0;
		e->rdep_ok = sift_lookup_rdep_dirty_granules(dlp, phys_ng, dirty,
													 &e->rdep_dirty_bm, &e->rdep_nchanged);
		e->rdep_entity_stamp = dlp->hdr.entity_stamp;
		e->rdep_lookup_stamp = dlp->hdr.lookup_stamp;
		e->rdep_ready = true;
		MemoryContextSwitchTo(saved);
		if (dirty != NULL)
			(void) sift_plan_budget_charge(budget,
										   (uint64) (dirty->entity_ids.n + dirty->map_hashes.n) * 64 +
										   (uint64) e->rdep_nchanged * 4);
	}
	if (e->bypass_only || (e->rdep_ok && !range_has_rdep_hit(e, range->physical_start, check_len)))
	{
		if (note_stats)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, check_len);
		return false;
	}
	if (!dlp->deps_loaded)
	{
		sift_derived_list_load_deps(dlp);
		(void) sift_plan_budget_charge(budget, dlp->deps_v2_len > 0 ? dlp->deps_v2_len : BLCKSZ);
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
		dep = sift_derived_list_granule_dependent(dlp, pslot);
		unchanged = !dep || sift_derived_list_refs_match(dlp, pslot, cache, &route_changed);
		if (dlp->deps_v2_slots != NULL)
			(void) sift_plan_budget_charge(budget, dlp->deps_v2_slots[pslot].refs_len + 64);
		else if (dlp->refs != NULL)
			(void) sift_plan_budget_charge(budget, dlp->refs[pslot].len + 64);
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

static bool
route_range_pruned(Relation index, SiftLookupPlanCtx *lctx, const SiftDerivedLedger *ledger,
				   const SiftDerivedRecord *rec, const SiftDerivedPayloadRange *range,
				   const SiftPreaggIndexSpec *spec, SiftDerivedListBuildView *view,
				   struct SiftJournalVerdict *verdict, bool *stamps_matched)
{
	*stamps_matched = false;
	if (lctx == NULL || lctx->route == NULL)
		return false;
	if (ledger->lookup_certified)
	{
		if (lctx->cert_dirty_ready && lctx->cert_route_exact &&
			sift_lookup_route_payload_clean(lctx->route, lctx->cert_affected_bm, range->payload_id))
			return true;
		return false;
	}
	if ((rec->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0)
	{
		SiftDerivedListPart synth = sift_derived_list_stamp_part(&view->header, index, view->where,
																 &rec->lookup_stamp[0],
																 &rec->lookup_stamp[1]);
		if (verdict != NULL && sift_derived_list_stamps_current(verdict, &synth, view->snapshot))
		{
			*stamps_matched = true;
			return true;
		}
		{
			const SiftLookupDirtyView *dirty = sift_derived_list_dirty_view_for_view(
				&spec->lookup, spec->plan.ncols, view, &synth.hdr, NULL, CurrentMemoryContext);

			if (dirty != NULL)
			{
				bool		exact = false;
				const uint8 *bm = sift_lookup_route_affected(lctx->route, dirty, lctx->budget, &exact);

				if (exact && sift_lookup_route_payload_clean(lctx->route, bm, range->payload_id))
					return true;
			}
		}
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
					  SiftLookupPlanCtx *lctx,
					  bool stop_on_first_dirty,
					  bool note_stats,
					  uint64 *dirty_bits,
					  SiftLookupPartImpact *impact)
{
	const uint64 gen = source->part.part_gen;
	const uint32 ng_total = Max(source->part.ngranules, 1U);
	const bool	cert_clean = lctx != NULL && lctx->cert_all_clean;
	uint32		covered = 0;
	SiftDerivedRangeIter it;
	MemoryContext plan_cx = NULL;
	MemoryContext payload_cx = NULL;
	HTAB	   *payloads = NULL;
	bool		any_moved = false;
	bool		all_stamps_current = true;
	bool		pruned = false;
	bool		bail = false;
	SiftPlanBudget *budget = lctx != NULL ? lctx->budget : NULL;

	const bool	route_only = impact == NULL;

	sift_phase_visit(sift_resource_id(col_lookup_deps, lookup_plan_part_visits, count));
	if (!route_only)
	{
		memset(impact, 0, sizeof(*impact));
		impact->ngranules = ng_total;
	}
	if (ledger == NULL || view == NULL || view->snapshot == NULL)
	{
		if (route_only)
			return false;
		impact->dirty_granules = ng_total;
		impact->kinds = SIFT_LOOKUP_IMPACT_FULL;
		mark_range(dirty_bits, 0, ng_total);
		return false;
	}
	if (route_only && !cert_clean &&
		(lctx == NULL || !ledger->lookup_certified || !lctx->cert_dirty_ready || !lctx->cert_route_exact))
		return false;
	if (!cert_clean && !route_only)
	{
		if (lctx != NULL && lctx->cert_dirty_ready)
			any_moved = lctx->cert_any_moved;
		if (lctx == NULL || !lctx->cert_dirty_ready || !lctx->cert_route_exact)
			pruned = base_part_pruned(base, spec, source, ledger, view, lctx, budget, &any_moved);
	}
	sift_derived_range_iter_init(&it, ledger, gen);
	{
		SIFT_LINEAR_WALK(range_w, ng_total);

		while (sift_derived_range_iter_next(&it))
		{
			const SiftDerivedRecord *rec = &it.record;
			const SiftDerivedPayloadRange range = it.range;
			const uint32 span = Max(range.len, 1U);
			bool		stamps_matched = false;
			PlanPayloadSummary *e;
			bool		found = false;

			SIFT_WALK_STEP(range_w);
			if (range.logical_start != covered || !range.payload_id)
			{
				if (route_only)
					return false;
				impact->dirty_granules += ng_total - covered;
				impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
				mark_range(dirty_bits, covered, ng_total - covered);
				bail = true;
				break;
			}
			if (cert_clean)
			{
				covered += span;
				continue;
			}
			if (pruned)
			{
				if (note_stats)
					SIFT_PREAGG_STAT_ADD(lookup_exact_matches, span);
				covered += span;
				continue;
			}
			if (route_range_pruned(index, lctx, ledger, rec, &range, spec, view, verdict, &stamps_matched))
			{
				if (!stamps_matched)
				{
					all_stamps_current = false;
					if (note_stats)
						SIFT_PREAGG_STAT_ADD(lookup_exact_matches, span);
				}
				covered += span;
				continue;
			}
			if (route_only)
				return false;
			if (lctx != NULL && lctx->cert_dirty_ready && lctx->cert_route_exact && !pruned)
			{
				pruned = base_part_pruned(base, spec, source, ledger, view, lctx, budget, &any_moved);
				if (pruned)
				{
					if (note_stats)
						SIFT_PREAGG_STAT_ADD(lookup_exact_matches, span);
					covered += span;
					continue;
				}
			}
			if (plan_cx == NULL)
			{
				HASHCTL		ctl;

				plan_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup impact plan");
				payload_cx = sift_mem_allocset_create(plan_cx, "sift lookup impact payload");
				ctl = (HASHCTL) {.keysize = sizeof(uint64), .entrysize = sizeof(PlanPayloadSummary), .hcxt = plan_cx};
				payloads = hash_create("sift lookup impact payloads", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			}
			e = hash_search(payloads, &range.payload_id, HASH_ENTER, &found);
			if (!found)
				memset((char *) e + sizeof(e->payload_id), 0, sizeof(*e) - sizeof(e->payload_id));
			if (found && e->view_ok && e->rdep_ready)
			{
				SiftConnStamp es = e->base_entity_stamp;
				SiftConnStamp ls = e->base_lookup_stamp;

				sift_derived_apply_lookup_cert(ledger, rec, &es, &ls);
				if (memcmp(&es, &e->rdep_entity_stamp, sizeof(es)) == 0 &&
					memcmp(&ls, &e->rdep_lookup_stamp, sizeof(ls)) == 0)
				{
					const uint32 check_len = range.len > 0 ? range.len : e->phys_ng;

					if ((uint64) range.physical_start + check_len <= e->phys_ng &&
						(e->bypass_only || (e->rdep_ok && !range_has_rdep_hit(e, range.physical_start, check_len))))
					{
						all_stamps_current = false;
						if (note_stats)
							SIFT_PREAGG_STAT_ADD(lookup_exact_matches, check_len);
						covered += span;
						continue;
					}
				}
			}
			{
				MemoryContext saved = MemoryContextSwitchTo(payload_cx);
				SiftPart   *part = sift_part_open_desc(index, &rec->part, SIFT_DERIVED_PART_ID);
				SiftDerivedListPart *dlp = sift_derived_list_open_plan(index, part);

				(void) sift_plan_budget_charge(budget, BLCKSZ);
				if (dlp == NULL)
					SIFT_CORRUPT(index, "A lookup preaggregate part has no list header.");
				if (!found)
				{
					e->phys_ng = part->hdr.ngranules;
					e->base_entity_stamp = dlp->hdr.entity_stamp;
					e->base_lookup_stamp = dlp->hdr.lookup_stamp;
					e->view_ok = sift_derived_list_matches_view(dlp, view);
				}
				sift_derived_apply_lookup_cert(ledger, rec, &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
				if (!e->view_ok)
				{
					all_stamps_current = false;
					impact->dirty_granules += span;
					impact->kinds |= SIFT_LOOKUP_IMPACT_FULL;
					mark_range(dirty_bits, covered, span);
					bail = stop_on_first_dirty;
				}
				else if (verdict != NULL && sift_derived_list_stamps_current(verdict, dlp, view->snapshot))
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
						bail = plan_payload_range(e, dlp, plan_cx, &range, span, cache, budget,
												  stop_on_first_dirty, note_stats, dirty_bits, impact);
				}
				MemoryContextSwitchTo(saved);
				MemoryContextReset(payload_cx);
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
	if (route_only)
		return covered == source->part.ngranules;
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
