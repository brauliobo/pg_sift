#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/derived/coverage.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/pred/pred.h"
#include "col/f2/scope/route.h"
#include "col/f2/slab_view.h"
#include "core/maint/sched.h"

static void
note_preagg_fallback(SiftAggPreagg *pa, SiftPreaggFallbackReason why)
{
	const char *slug = sift_preagg_fallback_slug(why);

	if (pa != NULL && pa->stats != NULL && slug != NULL && pa->stats->coverage.reason[0] == '\0')
		strlcpy(pa->stats->coverage.reason, slug, sizeof(pa->stats->coverage.reason));
}

void
sift_agg_preagg_attach(SiftAggPreagg *pa, Relation heap, Relation base)
{
	if (pa != NULL && OidIsValid(pa->spec->derived_preagg))
	{
		if (sift_preagg_stored_open(&pa->stored, heap, base, pa->spec->derived_preagg, pa->spec->fact_quals, -1))
		{
			pa->base = base;
			if (!pa->spec->derived_quals_implied && pa->spec->vqual != NIL)
			{
				const SiftAggSpec *res = sift_preagg_stored_residual(&pa->stored, pa->spec);
				const int	nq = list_length(res->vqual);

				pa->stored_quals = NULL;
				pa->stored_nquals = 0;
				pa->stored_nqual_leaves = 0;
				pa->stored_quals_unusable = false;
				if (nq > 0)
				{
					int			nleaves = 0;
					SiftPreaggQual *sq = palloc0(nq * sizeof(*sq));

					foreach_ptr(Node, qual, res->vqual)
						if (!sift_agg_preagg_compile_qual(qual, &sq[foreach_current_index(qual)], &nleaves))
						{
							pfree(sq);
							sq = NULL;
							pa->stored_quals_unusable = true;
							note_preagg_fallback(pa, SIFT_PREAGG_FB_QUALS_UNUSABLE);
							break;
						}
					if (sq != NULL)
					{
						pa->stored_quals = sq;
						pa->stored_nquals = nq;
						pa->stored_nqual_leaves = nleaves;
					}
				}
			}
		}
		else
		{
			note_preagg_fallback(pa, SIFT_PREAGG_FB_OPEN_FAILED);
			sift_maint_rel_obs_note_preagg(MyDatabaseId, pa->spec->derived_preagg, 0, 0, 1);
		}
	}
}

void
sift_agg_preagg_close_stored(SiftAggPreagg *pa)
{
	if (pa != NULL && pa->stored.index != NULL)
	{
		Oid			relid = RelationGetRelid(pa->stored.index);

		if (pa->stored.scanned)
		{
			if (pa->stats != NULL && pa->stats->rows > 0)
				sift_maint_rel_obs_note_preagg(MyDatabaseId, relid, 0, pa->stats->rows, 0);
		}
		else if (pa->stats != NULL && (pa->stats->rows > 0 || pa->stats->grans > 0))
			sift_maint_rel_obs_note_preagg(MyDatabaseId, relid, 0, 0, 1);
	}
	sift_preagg_stored_close(&pa->stored);
	sift_preagg_stored_close(&pa->month_stored);
}

static int
by_generation(const void *a, const void *b)
{
	uint64 x = ((const LivePart *) a)->desc->part_gen;
	uint64 y = ((const LivePart *) b)->desc->part_gen;

	return (x > y) - (x < y);
}

static bool
dv_gran_matches(const SiftDvGran *baseline, const SiftDvGran *dead, Snapshot snap)
{
	uint64		bm[SIFT_DV_MASK_WORDS];
	uint64		dm[SIFT_DV_MASK_WORDS];
	const uint32 bn = baseline != NULL ? sift_dv_mask64(baseline, NULL, bm) : 0;
	const uint32 dn = dead != NULL ? sift_dv_mask64(dead, snap, dm) : 0;

	return bn == dn && (bn == 0 || memcmp(bm, dm, sizeof(bm)) == 0);
}

static SiftColDeltaPartMap *
prior_cd_for_offer(const SiftAggPreagg *pa, const SiftF2GranOffer *o, SiftPreaggCdDigest applied)
{
	const SiftPlanSnapshot *plan;

	if (applied.delta_cut == 0 || o->rel == NULL || o->desc == NULL || o->snap == NULL)
		return NULL;
	plan = sift_plan_cache_get(o->rel, CurrentMemoryContext);
	if (plan == NULL || plan->tails == NULL)
		return NULL;
	for (int k = 0; k < plan->npartitions; k++)
	{
		if (!plan->tails[k].has_col_delta)
			continue;
		for (int j = 0; j < plan->partlists[k].nparts; j++)
			if (plan->partlists[k].parts[j].part_gen == o->desc->part_gen)
				return sift_preagg_cd_prior_granule(o->rel, &plan->partitions[k], &plan->tails[k],
													plan->manifest_version, o->desc->part_gen,
													o->desc->ngranules, o->g, o->snap,
													pa->stored.att_bloom, pa->stored.inputs,
													pa->stored.binding.store, applied);
	}
	return NULL;
}

static const char *
adjust_part(SiftAggPreagg *pa, SiftPreaggGran *gran, uint32 base_cells, uint32 *work_cap, const LivePart *p,
			const SiftF2GranOffer *filter, SiftDeltaStats *cost)
{
	const SiftPartDesc *desc = p->desc;
	SiftF2GranOffer o = *filter;
	SiftF2PartPin *pin;
	SiftDeltaReader reader = {.snapshot = o.snap};
	const SiftDv *prior = NULL;
	const SiftGranuleStateSec *cd_sec = NULL;
	const bool	has_cd = (p->record->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
	const char *reason = NULL;
	uint64 before = cost->granules;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, adjust_part_visits, count));
	if (p->tail == NULL || (!has_cd && !p->tail->has_col_delta && p->pending == NULL &&
		sift_preagg_dv_current(p->record, desc)))
		return NULL;
	pin = sift_f2_pin_hold(sift_f2_scan_pin(o.rel, desc, p->entry->part_id));
	o.part = pin->part;
	o.desc = desc;
	o.px = p->pending;
	if (p->tail->has_col_delta)
	{
		SiftXidCache xc;

		sift_xid_cache_init(&xc, o.snap);
		sift_f2_delta_ops.open(&reader, &(SiftDeltaPart) {o.rel, p->entry, p->tail, p->version, pin->part, &xc, NULL});
	}
	if (p->record->link.src_ndead > 0)
	{
		prior = sift_preagg_part_baseline(&pa->stored, p->record, pin->gdir, desc->ngranules);
		if (prior == NULL)
			reason = "baseline_dv_unavailable";
	}
	if (reason == NULL && has_cd)
		cd_sec = sift_preagg_stored_cd(&pa->stored, p->record);
	for (o.g = 0; reason == NULL && o.g < desc->ngranules; o.g++)
	{
		const SiftDvGran *baseline = prior ? sift_dv_granule(prior, o.g) : NULL;

		CHECK_FOR_INTERRUPTS();
		o.gd = &pin->gdir[o.g];
		o.dead = sift_f2_pin_dv_granule(o.rel, pin, o.g);
		o.patch = sift_f2_delta_ops.changes(reader.source, o.g);
		o.pend_hit = o.px != NULL && (o.patch != NULL ||
			sift_pdel_idx_may_hit_granule(o.px, &sift_f2_pin_tidx(o.rel, pin)[o.g]));
		SiftColDeltaPartMap *prior_cd = NULL;
		const SiftColDeltaGranMap *prior_gm = NULL;
		bool		has_applied = false,
					cd_matches = true,
					dv_diff = false;
		SiftDerivedCoverage cov;

		if (has_cd)
		{
			const SiftPreaggCdDigest applied = sift_preagg_cd_slot(cd_sec, o.g);

			if (!sift_preagg_cd_is_zero(applied))
			{
				const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(o.patch, pa->stored.att_bloom,
																			 pa->stored.inputs, pa->stored.binding.store);

				has_applied = true;
				cd_matches = sift_preagg_cd_equal(cur, applied);
				dv_diff = o.pend_hit || !dv_gran_matches(baseline, o.dead, o.snap);
				if (!cd_matches || dv_diff)
				{
					prior_cd = sift_preagg_cd_prior_granule(o.rel, p->entry, p->tail, p->version,
															desc->part_gen, desc->ngranules, o.g, o.snap,
															pa->stored.att_bloom, pa->stored.inputs,
															pa->stored.binding.store, applied);
					prior_gm = prior_cd != NULL ? sift_col_delta_gran_map(prior_cd, o.g) : NULL;
				}
			}
		}
		cov = sift_derived_classify_leaf(&(SiftDerivedLeafInput) {
			.has_derived = true,
			.live_enabled = pa->stored.live,
			.has_prior_cd = has_applied,
			.cd_matches = cd_matches,
			.prior_cd_ready = prior_gm != NULL,
			.has_col_delta = o.patch != NULL && (!has_applied || !cd_matches),
			.has_dv_delta = has_applied ? dv_diff : ((o.dead != NULL && o.dead->ndead > 0) || baseline != NULL || o.pend_hit),
			.baseline_valid = true,
			.delta_bounded = true
		});
		if (cov == SIFT_COV_DIRECT)
			continue;
		if (cov == SIFT_COV_REFOLD)
			reason = !cd_matches ? "col_delta_mismatch" : "col_delta_dv_mismatch";
		else
			reason = sift_agg_preagg_live(pa, &o, baseline, prior_gm, gran, base_cells, work_cap, cost);
		sift_col_delta_part_map_free(prior_cd);
	}
	sift_f2_delta_ops.close(&reader);
	sift_f2_pin_unhold(pin);
	cost->parts += before != cost->granules;
	return reason;
}

static bool
prepare_live(SiftAggPreagg *pa, SiftPreaggGran *gran, const SiftF2GranOffer *o, const SiftDerivedRecord *record,
			 const LivePart *parts, int count, SiftDeltaStats *cost)
{
	const char *reason = NULL;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, prepare_live_visits, count));
	if (parts != NULL)
	{
		const uint32 base_cells = gran->ncells;
		uint32		work_cap = 0;

		for (int i = 0; i < count && reason == NULL; i++)
			if (record->link.src_gen != SIFT_DERIVED_GLOBAL_GEN ||
				(parts[i].record->link.flags & SIFT_DERIVED_GLOBAL_MEMBER))
				reason = adjust_part(pa, gran, base_cells, &work_cap, &parts[i], o, cost);
	}
	else if (o->gd != NULL && pa->stored.live &&
			 (o->patch || o->pend_hit || o->dead || record->link.src_ndead ||
			  (record->link.flags & SIFT_DERIVED_BATCH_CD)))
	{
		const SiftDvGran *baseline = NULL;

		if (record->link.src_ndead)
		{
			if (pa->stored.granularity != SIFT_PREAGG_GRANULE || (record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				SiftPreaggFallbackReason why = SIFT_PREAGG_FB_NONE;

				if (sift_preagg_stored_granule_why(&pa->stored, o, &why) != NULL)
					return true;
				note_preagg_fallback(pa, why);
				return false;
			}
			baseline = sift_preagg_gran_baseline(&pa->stored, record, o);
		}
		SiftColDeltaPartMap *prior_cd = NULL;
		const SiftColDeltaGranMap *prior_gm = NULL;
		bool		has_applied = false,
					cd_matches = true,
					dv_diff = false;
		SiftDerivedCoverage cov;

		if (record->link.flags & SIFT_DERIVED_BATCH_CD)
		{
			const SiftGranuleStateSec *cd = pa->pb.bound && pa->pb.derived &&
				pa->pb.part != NULL && pa->pb.part->hdr.part_gen == record->link.derived_gen ?
				pa->pb.cd : sift_preagg_stored_cd(&pa->stored, record);
			const SiftPreaggCdDigest applied = sift_preagg_cd_slot(cd, sift_derived_payload_slot(record, o->g));

			if (!sift_preagg_cd_is_zero(applied))
			{
				const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(o->patch, pa->stored.att_bloom,
																			 pa->stored.inputs, pa->stored.binding.store);

				has_applied = true;
				cd_matches = sift_preagg_cd_equal(cur, applied);
				dv_diff = o->pend_hit || !dv_gran_matches(baseline, o->dead, o->snap);
				if (!cd_matches || dv_diff)
				{
					prior_cd = prior_cd_for_offer(pa, o, applied);
					prior_gm = prior_cd != NULL ? sift_col_delta_gran_map(prior_cd, o->g) : NULL;
				}
			}
		}
		cov = sift_derived_classify_leaf(&(SiftDerivedLeafInput) {
			.has_derived = true,
			.live_enabled = pa->stored.live,
			.has_prior_cd = has_applied,
			.cd_matches = cd_matches,
			.prior_cd_ready = prior_gm != NULL,
			.has_col_delta = o->patch != NULL && (!has_applied || !cd_matches),
			.has_dv_delta = has_applied ? dv_diff : (o->dead != NULL || o->pend_hit || baseline != NULL),
			.baseline_valid = true,
			.delta_bounded = true
		});
		if (cov == SIFT_COV_DIRECT)
			return true;
		if (cov == SIFT_COV_REFOLD)
			reason = !cd_matches ? "col_delta_mismatch" : "col_delta_dv_mismatch";
		else
		{
			reason = sift_agg_preagg_live(pa, o, baseline, prior_gm, gran, gran->ncells, NULL, cost);
			cost->parts = cost->granules && pa->last_corrected_gen != o->desc->part_gen;
		}
		sift_col_delta_part_map_free(prior_cd);
	}
	if (reason != NULL)
	{
		strlcpy(pa->stats->coverage.reason, reason, sizeof(pa->stats->coverage.reason));
		return false;
	}
	return true;
}

static bool
fold_derived(SiftAggPreagg *pa, const SiftDerivedRecord *record, const SiftF2GranOffer *offer, uint32 g,
			 const LivePart *parts, int count, uint64 ng)
{
	PartBind   *pb = &pa->pb;
	SiftF2GranOffer bound = *offer;
	SiftPreaggGran gran;
	MemoryContext old;
	bool        done;
	SiftDeltaStats cost = {0};

	bound.phys = NULL;
	if (pa->spec->derived_quals_implied)
		bound.npreds = 0;
	else if (bound.npreds > 0 && RelationGetIndexPredicate(pa->stored.index) != NIL)
	{
		Bitmapset  *implied = sift_preagg_stored_implied_preds(&pa->stored, bound.rel, bound.schema, bound.preds, bound.npreds);

		if (implied != NULL)
		{
			SiftColPred *kept = palloc_array(SiftColPred, bound.npreds);
			SiftPredSet *kept_psets = bound.psets != NULL ? palloc_array(SiftPredSet, bound.npreds) : NULL;
			bool	   *kept_dec = bound.decided != NULL ? palloc_array(bool, bound.npreds) : NULL;
			const SiftZone **kept_zones = bound.zones != NULL ? palloc_array(const SiftZone *, bound.npreds) : NULL;
			bool	   *kept_exc = bound.exceptions != NULL ? palloc_array(bool, bound.npreds) : NULL;
			int			nkept = 0;

			for (int k = 0; k < bound.npreds; k++)
				if (!bms_is_member(k, implied))
				{
					kept[nkept] = bound.preds[k];
					if (kept_psets != NULL)
						kept_psets[nkept] = bound.psets[k];
					if (kept_dec != NULL)
						kept_dec[nkept] = bound.decided[k];
					if (kept_zones != NULL)
						kept_zones[nkept] = bound.zones[k];
					if (kept_exc != NULL)
						kept_exc[nkept] = bound.exceptions[k];
					nkept++;
				}
			bound.preds = kept;
			bound.psets = kept_psets;
			bound.decided = kept_dec;
			bound.zones = kept_zones;
			bound.exceptions = kept_exc;
			bound.npreds = nkept;
			bms_free(implied);
		}
	}
	{
		const uint16 want_tag = sift_preagg_record_section(&pa->stored, record, offer);
		const bool	hit_cur = pb->bound && pb->derived && pb->gen == offer->desc->part_gen &&
			pb->part->hdr.part_gen == record->link.derived_gen && pb->pp != NULL &&
			pb->pp->sec_tag == want_tag;

		if (!hit_cur)
		{
			const bool	hit_alt = pa->pb_alt.bound && pa->pb_alt.derived &&
				pa->pb_alt.gen == offer->desc->part_gen &&
				pa->pb_alt.part->hdr.part_gen == record->link.derived_gen &&
				pa->pb_alt.pp != NULL && pa->pb_alt.pp->sec_tag == want_tag;

			if (hit_alt || (pb->bound && pb->derived &&
							(!pa->pb_alt.bound || !pa->pb_alt.derived ||
							 pb->part->hdr.ngranules >= pa->pb_alt.part->hdr.ngranules)))
			{
				PartBind	tmp_pb;
				MemoryContext tmp_cx;

				if (pa->pcx_alt == NULL)
					pa->pcx_alt = sift_mem_allocset_exact_create(MemoryContextGetParent(pa->pcx), "sift agg preagg part");
				tmp_pb = pa->pb;
				pa->pb = pa->pb_alt;
				pa->pb_alt = tmp_pb;
				tmp_cx = pa->pcx;
				pa->pcx = pa->pcx_alt;
				pa->pcx_alt = tmp_cx;
			}
			if (!hit_alt && !sift_agg_preagg_bind_part(pa, &bound, record))
			{
				note_preagg_fallback(pa, SIFT_PREAGG_FB_PART_BIND_FAILED);
				return false;
			}
		}
	}
	if (!pb->usable || !sift_agg_preagg_preds_answerable(pb, &bound) || !sift_agg_preagg_quals_safe(pb, &bound))
	{
		note_preagg_fallback(pa, SIFT_PREAGG_FB_PREDS_UNANSWERABLE);
		return false;
	}
	if (pb->residual_fclause_mask != 0 && !sift_agg_preagg_residual_empty(pa, pb, offer))
		return false;
	MemoryContextReset(pa->gcx);
	old = MemoryContextSwitchTo(pa->gcx);
	{
		bool		need_live = false;

		if (parts != NULL)
		{
			for (int i = 0; i < count; i++)
			{
				const LivePart *p = &parts[i];

				if (record->link.src_gen == SIFT_DERIVED_GLOBAL_GEN &&
					!(p->record->link.flags & SIFT_DERIVED_GLOBAL_MEMBER))
					continue;
				if (p->tail != NULL &&
					((p->record->link.flags & SIFT_DERIVED_BATCH_CD) != 0 ||
					 p->tail->has_col_delta || p->pending != NULL ||
					 !sift_preagg_dv_current(p->record, p->desc)))
				{
					need_live = true;
					break;
				}
			}
		}
		else if (offer->gd != NULL && pa->stored.live &&
				 (offer->patch != NULL || offer->pend_hit || offer->dead != NULL ||
				  record->link.src_ndead != 0 || (record->link.flags & SIFT_DERIVED_BATCH_CD) != 0))
			need_live = true;

		if (!need_live && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA)
		{
			SiftPreaggReadSpec rspec;

			sift_agg_preagg_build_read_spec(pa, pb, &bound, true, &rspec);
			sift_preagg_gran_read_projected(pb->rel, pb->pp, pb->cube, g, &rspec, &gran);
		}
		else
			sift_preagg_gran_read(pb->rel, pb->pp, pb->cube, g, &gran);
	}
	if (gran.pruned_all)
		done = true;
	else if (gran.ncells == 0)
	{
		note_preagg_fallback(pa, SIFT_PREAGG_FB_EMPTY_CELLS);
		done = false;
	}
	else if (gran.soa == NULL && !prepare_live(pa, &gran, offer, record, parts, count, &cost))
	{
		note_preagg_fallback(pa, SIFT_PREAGG_FB_LIVE_PREPARE_FAILED);
		done = false;
	}
	else if (!sift_agg_preagg_fold_cells(pa, pb, &bound, &gran))
	{
		note_preagg_fallback(pa, SIFT_PREAGG_FB_FOLD_FAILED);
		done = false;
	}
	else
		done = true;
	MemoryContextSwitchTo(old);
	if (done)
	{
		cost.direct = ng - cost.granules;
		sift_delta_stats_merge(&pa->stats->coverage, &cost);
		if (cost.parts && parts == NULL)
			pa->last_corrected_gen = offer->desc->part_gen;
		sift_preagg_stored_scan(&pa->stored);
		pa->stats->derived_preagg_used = true;
		pa->stats->derived_preagg_oid = RelationGetRelid(pa->stored.index);
		pa->stats->derived_preagg_cube = (int16) pb->cube;
		pa->stats->derived_preagg_cube_set = true;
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

static bool
fold_part(SiftAggPreagg *pa, const SiftPartDesc *part, bool visible, const SiftF2GranOffer *filter)
{
	const SiftDerivedRecord *record;
	SiftF2GranOffer offer;

	if (pa == NULL || pa->stored.index == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE ||
		!sift_agg_group_takes_cells(pa->group))
		return false;
	record = sift_preagg_stored_part(&pa->stored, part);
	if (record == NULL || (!visible && !tracked_part_visible(pa, part)))
		return false;
	offer = *filter;
	offer.desc = part;
	if (!fold_derived(pa, record, &offer, 0, NULL, 0, part->ngranules))
		return false;
	pa->stats->grans_preagg += part->ngranules;
	return true;
}

bool
sift_agg_preagg_try_part(SiftAggPreagg *pa, const SiftPartDesc *part, const SiftColSchema *schema, bool visible)
{
	return pa != NULL && pa->stored_nquals == 0 && !pa->stored_quals_unusable &&
		fold_part(pa, part, visible, &(SiftF2GranOffer) {.rel = pa->base,.schema = schema});
}

static bool
stored_plan_preds_ok(const SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	const SiftPreaggStored *stored = &pa->stored;
	Bitmapset  *implied = NULL;
	bool		ok;

	if (pa->spec->derived_quals_implied || o->npreds == 0 || o->rows_pass)
		return true;
	if (stored->plan_layout.ncubes <= 0)
		return false;
	if (RelationGetIndexPredicate(stored->index) != NIL)
		implied = sift_preagg_stored_implied_preds(stored, o->rel, o->schema, o->preds, o->npreds);
	ok = sift_preagg_plan_layout_preds_ok(&(SiftPreaggPlanPredQuery) {
		.layout = &stored->plan_layout, .offer = o,
		.preds = o->preds, .npred = o->npreds,
		.implied = implied, .want_kind = -1
	});
	if (implied != NULL)
		bms_free(implied);
	return ok;
}

static bool
row_open_month_partner(SiftAggPreagg *pa, const SiftF2GranOffer *o, int date_leaf)
{
	const Oid	am = sift_catalog()->preagg_am;
	Relation	heap;
	List	   *indexes;
	Oid			day_oid;

	if (pa->month_stored_tried)
		return pa->month_stored.index != NULL;
	pa->month_stored_tried = true;
	if (!OidIsValid(am) || pa->base == NULL || pa->stored.index == NULL || o->rel == NULL)
		return false;
	day_oid = RelationGetRelid(pa->stored.index);
	if (o->rel->rd_rel->relkind == RELKIND_RELATION)
		heap = o->rel;
	else if (o->rel->rd_rel->relkind == RELKIND_INDEX && o->rel->rd_index != NULL)
		heap = table_open(o->rel->rd_index->indrelid, NoLock);
	else
		return false;
	indexes = RelationGetIndexList(heap);
	foreach_oid(ixoid, indexes)
	{
		SiftPreaggStored st = {0};

		if (ixoid == day_oid)
			continue;
		if (get_rel_relam(ixoid) != am)
			continue;
		if (!sift_preagg_stored_open(&st, heap, pa->base, ixoid, pa->spec->fact_quals, -1))
			continue;
		if (st.plan_layout.ncubes > 0 &&
			sift_agg_preagg_cube_is_month_for_leaf(&st.plan_layout.cube[0], date_leaf))
		{
			pa->month_stored = st;
			list_free(indexes);
			if (heap != o->rel)
				table_close(heap, NoLock);
			return true;
		}
		sift_preagg_stored_close(&st);
	}
	list_free(indexes);
	if (heap != o->rel)
		table_close(heap, NoLock);
	return false;
}

static bool
row_try_combine_month_day(SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	int			lo_idx, hi_idx, date_leaf;
	SiftPreaggMonthDaySplit split;
	const SiftDerivedRecord *day_rec;
	const SiftDerivedRecord *month_rec;
	SiftColPred *preds;
	SiftColPred orig_lo, orig_hi;
	SiftColValue tmp_lo = {0};
	SiftColValue tmp_hi = {0};
	SiftPreaggStored saved_stored;
	bool		ok = true;
	bool		fold_month_now = true;

	if (o->npreds < 2 || o->preds == NULL || o->schema == NULL ||
		pa->stored.plan_layout.ncubes <= 0 ||
		!sift_agg_preagg_find_date_span(o->preds, o->npreds, o->schema,
										&lo_idx, &hi_idx, &date_leaf, &split) ||
		!sift_agg_preagg_cube_is_day_for_leaf(&pa->stored.plan_layout.cube[0], date_leaf))
		return false;
	if (!row_open_month_partner(pa, o, date_leaf))
		return false;
	day_rec = sift_preagg_stored_granule_why(&pa->stored, o, NULL);
	if (day_rec == NULL || day_rec->link.derived_gen == 0)
		return false;
	if (pa->month_stored.granularity != SIFT_PREAGG_GRANULE)
	{
		if (pa->month_part_gen == o->desc->part_gen)
		{
			if (!pa->month_part_ok)
				return false;
			fold_month_now = false;
			month_rec = NULL;
		}
		else
		{
			month_rec = sift_preagg_stored_part(&pa->month_stored, o->desc);
			if (month_rec == NULL || month_rec->link.derived_gen == 0)
			{
				pa->month_part_gen = o->desc->part_gen;
				pa->month_part_ok = false;
				return false;
			}
		}
	}
	else
	{
		month_rec = sift_preagg_stored_granule_why(&pa->month_stored, o, NULL);
		if (month_rec == NULL || month_rec->link.derived_gen == 0)
			return false;
	}

	preds = (SiftColPred *) o->preds;
	orig_lo = preds[lo_idx];
	orig_hi = preds[hi_idx];
	preds[lo_idx].op = SIFT_COLOP_GE;
	preds[lo_idx].vals = &tmp_lo;
	preds[hi_idx].op = SIFT_COLOP_LE;
	preds[hi_idx].vals = &tmp_hi;

	if (fold_month_now)
	{
		SiftF2GranOffer month_offer = *o;
		const bool	is_part = pa->month_stored.granularity != SIFT_PREAGG_GRANULE;
		int			slot = is_part ? 0 : sift_preagg_stored_slot(month_rec, o->g);
		uint64		grans = is_part ? o->desc->ngranules : 1;

		if (is_part)
		{
			month_offer.g = 0;
			month_offer.gd = NULL;
			month_offer.phys = NULL;
		}
		tmp_lo.v.i = split.interior_lo;
		tmp_hi.v.i = split.interior_hi;
		saved_stored = pa->stored;
		pa->stored = pa->month_stored;
		pa->pb.bound = false;
		pa->pb_alt.bound = false;
		ok = stored_plan_preds_ok(pa, &month_offer) &&
			fold_derived(pa, month_rec, &month_offer, slot, NULL, 0, grans);
		pa->month_stored = pa->stored;
		pa->stored = saved_stored;
		pa->pb.bound = false;
		pa->pb_alt.bound = false;
		if (is_part)
		{
			pa->month_part_gen = o->desc->part_gen;
			pa->month_part_ok = ok;
		}
	}
	for (int i = 0; ok && i < split.nboundary; i++)
	{
		tmp_lo.v.i = split.boundary[i].lo;
		tmp_hi.v.i = split.boundary[i].hi;
		ok = fold_derived(pa, day_rec, o, sift_preagg_stored_slot(day_rec, o->g), NULL, 0, 1);
	}

	preds[lo_idx] = orig_lo;
	preds[hi_idx] = orig_hi;
	return ok;
}

bool
sift_agg_preagg_try_stored(SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	const SiftDerivedRecord *record;
	SiftPreaggFallbackReason why = SIFT_PREAGG_FB_NONE;

	if (pa->stored.index == NULL)
	{
		if (OidIsValid(pa->spec->derived_preagg) && pa->stats != NULL)
			pa->stats->coverage.residual++;
		return false;
	}
	if (!stored_plan_preds_ok(pa, o))
	{
		note_preagg_fallback(pa, SIFT_PREAGG_FB_PREDS_UNANSWERABLE);
		if (pa->stats != NULL)
			pa->stats->coverage.residual++;
		return false;
	}
	if (o->vis == SIFT_GVIS_PER_ROW)
		why = SIFT_PREAGG_FB_PER_ROW_VIS;
	else if (pa->stored.granularity != SIFT_PREAGG_GRANULE && o->desc->dv_blk != InvalidBlockNumber &&
			 (!(o->desc->flags & SIFT_PART_FLAG_DV_SETTLED) || o->snap == NULL ||
			  sift_vis_part_class(o->desc, false, sift_vis_snap_xmin(o->snap)) > SIFT_VIS_PART_SETTLED_DV))
		why = SIFT_PREAGG_FB_DV_UNSETTLED;
	else if (!sift_agg_preagg_granule_visible(pa, o) &&
			 !(pa->stored.live && FullTransactionIdIsValid(pa->vet->heard_xmin) &&
			   sift_part_inserts_visible(o->rel, o->part, o->snap)))
		why = SIFT_PREAGG_FB_GRANULE_NOT_VISIBLE;
	if (why != SIFT_PREAGG_FB_NONE)
	{
		note_preagg_fallback(pa, why);
		if (pa->stats != NULL)
			pa->stats->coverage.residual++;
		return false;
	}
	if (row_try_combine_month_day(pa, o))
		return true;
	if (pa->stored.live && pa->stored.granularity == SIFT_PREAGG_GRANULE &&
		!IsolationIsSerializable() && o->snap->snapshot_type == SNAPSHOT_MVCC)
		record = sift_preagg_live_record(&pa->stored, o->desc, o->g, &pa->stats->coverage);
	else
		record = sift_preagg_stored_granule_why(&pa->stored, o, &why);
	if (record != NULL && pa->stored.granularity != SIFT_PREAGG_GRANULE && o->part->hdr.ngranules != 1 &&
		sift_preagg_record_unit(&pa->stored, record, o->desc) != SIFT_PREAGG_UNIT_PER_GRANULE &&
		!sift_preagg_offer_reads_partials(&pa->stored, record, o))
	{
		record = NULL;
		why = SIFT_PREAGG_FB_PART_MULTI_GRANULE;
	}
	if (record == NULL || record->link.derived_gen == 0)
	{
		if (why == SIFT_PREAGG_FB_NONE)
			why = SIFT_PREAGG_FB_GRANULE_NOT_STORED;
		note_preagg_fallback(pa, why);
		if (pa->stats != NULL)
			pa->stats->coverage.residual++;
		return false;
	}
	if (!fold_derived(pa, record, o, sift_preagg_stored_slot(record, o->g), NULL, 0, 1))
	{
		if (pa->stats != NULL)
			pa->stats->coverage.residual++;
		return false;
	}
	return true;
}

static bool
fold_global(SiftAggPreagg *pa, LivePart *parts, int n, int total, const SiftF2GranOffer *filter, uint64 *skip, int *nskip)
{
	const SiftDerivedRecord *global;
	SiftF2GranOffer offer = *filter;
	int members = 0;
	uint64 ng = 0;

	if (!sift_preagg_stored_ensure_ledger(&pa->stored))
		return false;
	global = sift_derived_record(&pa->stored.ledger, SIFT_DERIVED_GLOBAL_GEN);

	sift_phase_visit(sift_resource_id(col_preagg_overlay, fold_global_visits, count));
	if (global == NULL || global->link.derived_gen == 0)
		return false;
	for (int i = 0; i < pa->stored.ledger.n; i++)
	{
		SiftDerivedRecord item;
		const SiftDerivedRecord *r = sift_derived_get(&pa->stored.ledger, i, &item);

		members += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	}
	if (members > n || members == 0)
		return false;
	for (int i = 0; i < n; i++)
	{
		if (!(parts[i].record->link.flags & SIFT_DERIVED_GLOBAL_MEMBER))
			continue;
		skip[(*nskip)++] = parts[i].desc->part_gen;
		ng += parts[i].desc->ngranules;
	}
	if (*nskip != members)
		return false;
	offer.desc = &global->part;
	if (!fold_derived(pa, global, &offer, 0, parts, n, ng))
		return false;
	pa->stats->grans_preagg += ng;
	pa->stats->global_rollups_used++;
	pa->stats->unmerged_delta_parts += total - members;
	return true;
}

const SiftPlanSnapshot *
sift_agg_preagg_cover(SiftAggPreagg *pa, Relation heap, Relation base, Snapshot snap,
					   const SiftScopeRouter *router,
					   const SiftColPred *preds, int npreds, const uint64 **skip, int *nskip)
{
	const SiftPlanSnapshot *plan;
	SiftF2Store *store;
	int total;
	LivePart *units;
	uint64 *skipped;
	SiftF2GranOffer filter;
	int n = 0;

	if (pa == NULL || pa->stored.index == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE || *nskip != 0 ||
		IsolationIsSerializable() || snap->snapshot_type != SNAPSHOT_MVCC || !sift_agg_group_takes_cells(pa->group))
		return NULL;
	if (!RecoveryInProgress() && sift_stage_has_pending(base))
		sift_stage_flush(base);
	plan = sift_plan_cache_get(base, CurrentMemoryContext);
	store = sift_f2_store_open(base);
	if (heap == base)
		plan = sift_f2_slab_view(base, store, plan, CurrentMemoryContext);
	filter = (SiftF2GranOffer) {.rel = base,.schema = store->schema,.preds = preds,.npreds = npreds,.snap = snap,
		.psets = npreds > 0 ? sift_f2_pred_sets_new(CurrentMemoryContext, npreds) : NULL};
	units = sift_preagg_live_parts(&pa->stored, heap, base, store, &plan, &filter, &total, &n, &pa->stats->coverage);
	qsort(units, n, sizeof(*units), by_generation);
	skipped = palloc_array(uint64, Max(n, 1));
	if (router != NULL || pa->stored.granularity != SIFT_PREAGG_GLOBAL || !fold_global(pa, units, n, total, &filter, skipped, nskip))
	{
		*nskip = 0;
		for (int i = 0; i < n; i++)
		{
			LivePart unit = units[i];

			if (router != NULL && !sift_scope_router_wants_part(router, unit.desc->part_gen))
				continue;
			if (pa->stored.cursor)
			{
				unit.record = sift_preagg_live_record(&pa->stored, unit.desc, 0, &pa->stats->coverage);
				if (unit.record == NULL)
					continue;
			}
			filter.desc = unit.desc;
			if (fold_derived(pa, unit.record, &filter, 0, &unit, 1, unit.desc->ngranules))
			{
				skipped[(*nskip)++] = unit.desc->part_gen;
				pa->stats->grans_preagg += unit.desc->ngranules;
			}
		}
	}
	if (*nskip == 0)
		return NULL;
	*skip = skipped;
	return plan;
}

const SiftPlanSnapshot *
sift_agg_preagg_index_cover(SiftAggPreagg *pa, Relation heap, Relation index, Snapshot snap,
						   const SiftScopeRouter *router,
						   const ScanKeyData *keys, int nkeys, const uint64 **skip, int *nskip)
{
	SiftStoreQuals quals = {.possible = true};

	if (pa == NULL || pa->stored.index == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE)
		return NULL;
	if (nkeys > 0 && !pa->spec->derived_quals_implied)
		quals = sift_agg_preagg_scan_preds(index, keys, nkeys);
	if (!quals.possible || quals.recheck)
		return NULL;
	return sift_agg_preagg_cover(pa, heap, index, snap, router, quals.preds, quals.npreds, skip, nskip);
}
