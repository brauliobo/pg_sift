/*
 * col/f2/derived/dirty_plan.c - single snapshot-bound dirty-range execution plan
 * shared by health/status, serial refresh, parallel refresh, and continuation.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "agg/order/bsort.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/lookup/impact.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/visibility/visibility.h"
#include "table/f2/col_delta/col_delta.h"
#include "col/f2/derived/dirty_plan_internal.h"

#ifdef SIFT_TESTING
uint64		sift_test_dirty_plan_builds = 0;
#endif

static inline void
mark_bit(uint64 *bits, uint32 g)
{
	bits[g / 64] |= UINT64_C(1) << (g % 64);
}

static inline bool
test_bit(const uint64 *bits, uint32 g)
{
	return (bits[g / 64] & (UINT64_C(1) << (g % 64))) != 0;
}

static void
mark_range(uint64 *bits, uint32 start, uint32 count)
{
	for (uint32 g = start; g < start + count; g++)
		mark_bit(bits, g);
}

bool
sift_derived_range_has_dirty(const uint64 *bits, uint32 start, uint32 span)
{
	for (uint32 g = start; g < start + span; g++)
		if (test_bit(bits, g))
			return true;
	return false;
}

uint32
sift_derived_range_count_dirty(const uint64 *bits, uint32 start, uint32 span)
{
	uint32		count = 0;

	for (uint32 g = start; g < start + span; g++)
		if (test_bit(bits, g))
			count++;
	return count;
}

static uint64
ledger_part_bytes(const SiftDerivedLedger *ledger, uint64 src_gen)
{
	uint64		bytes = 0;
	int			pos = ledger != NULL ? sift_derived_lower(ledger, src_gen) : 0;
	SiftDerivedRecord item;

	if (ledger == NULL)
		return 0;
	while (sift_derived_next_record(ledger, src_gen, &pos, &item))
		bytes += item.part.nbytes;
	return bytes;
}

static bool
check_part_lineage(Relation base_rel, const SiftDerivedSourcePart *s, const SiftDerivedLedger *previous, bool by_granule)
{
	MemoryContext old;
	MemoryContext tmp;
	SiftCompactLineageView lin;
	bool		has;

	if (previous == NULL || previous->n == 0 || s->patched ||
		s->part.dv_blk != InvalidBlockNumber || s->part.ndead != 0 || s->part.col_delta_nblocks != 0)
		return false;
	old = CurrentMemoryContext;
	tmp = sift_mem_allocset_create(old, "sift derived plan lineage");
	MemoryContextSwitchTo(tmp);
	has = sift_compact_lineage_read_for_ledger(base_rel,
											   sift_part_open_desc(base_rel, &s->part, s->part_id),
											   previous, &lin);
	if (has)
	{
		if (lin.hdr.out_nrows != s->part.nrows)
			has = false;
		else if (by_granule && (lin.hdr.flags & (SIFT_CLNG_GRANULE_MAP | SIFT_CLNG_GRANULE_CONCAT)) != 0)
		{
			bool		any_present = false;

			for (uint32 k = 0; k < lin.hdr.nsources && has; k++)
			{
				const SiftDerivedRecord *sr = sift_derived_record(previous, lin.sources[k].src_gen);

				if (sr == NULL)
					continue;
				if ((sr->link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0)
					has = false;
				else
					any_present = true;
			}
			has = has && any_present;
		}
		else
			for (uint32 k = 0; k < lin.hdr.nsources && has; k++)
			{
				const SiftDerivedRecord *sr = sift_derived_record(previous, lin.sources[k].src_gen);

				if (sr == NULL || (sr->link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0)
					has = false;
			}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	return has;
}

typedef struct DvPayloadCacheEntry
{
	uint64		derived_gen;
	SiftPart   *dpart;
	bool		dicts_checked;
	bool		dicts_ok;
	bool		dv_loaded;
	const SiftDv *dv;
} DvPayloadCacheEntry;

static bool
dicts_need_dpart(const SiftDerivedRecord *r, const SiftPreaggIndexSpec *spec, const Bitmapset *local)
{
	if (r->link.flags & SIFT_DERIVED_BASE_DICT_REF)
		return false;
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!bms_is_member(leaf, local))
			return true;
	return false;
}

static DvPayloadCacheEntry *
dv_payload_cache_get(HTAB **cache, Relation index, const SiftDerivedRecord *r)
{
	DvPayloadCacheEntry *entry;
	bool		found;

	if (*cache == NULL)
	{
		HASHCTL		ctl = {
			.keysize = sizeof(uint64),
			.entrysize = sizeof(DvPayloadCacheEntry),
			.hcxt = CurrentMemoryContext
		};

		*cache = hash_create("sift dv diff payloads", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(*cache, &r->link.derived_gen, HASH_ENTER, &found);
	if (!found)
	{
		entry->dpart = sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID);
		entry->dicts_checked = false;
		entry->dicts_ok = false;
		entry->dv_loaded = false;
		entry->dv = NULL;
	}
	return entry;
}

static void
diff_preagg_dv_bits(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
					const SiftDerivedSourcePart *source, const SiftDerivedLedger *previous,
					SiftPart *bpart, const SiftGranuleDesc *dir, uint32 ng,
					bool by_granule, uint64 *dirty_bits, uint16 *reasons)
{
	const SiftPartDesc *desc = &source->part;
	const bool	has_dv = desc->dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(desc->flags & SIFT_PART_FLAG_DV_SETTLED);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) : NULL;
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	const Bitmapset *local = sift_preagg_part_dicts(base->rel, bpart, remap, spec, dicts);
	const SiftDv *cur_dv = NULL;
	const SiftDv *prior_dv = NULL;
	SiftDerivedPredicate predicate = {0};
	bool	   *pred_want = NULL;
	bool	   *pred_phys = NULL;
	MemoryContext gran_cx = NULL;
	SiftPreaggPartInput pred_input = {.base = base, .part = bpart, .remap = remap};
	HTAB	   *payload_cache = NULL;
	int			pos = sift_derived_lower(previous, desc->part_gen);
	SiftDerivedRecord r;
	uint32		covered = 0;

	if (has_dv && !unsettled)
	{
		uint16	   *grows = palloc_array(uint16, Max(ng, 1U));

		for (uint32 g = 0; g < ng; g++)
			grows[g] = dir[g].nrows;
		cur_dv = sift_dv_read(base->rel, desc, source->part_id, grows);
	}
	if (pos < previous->n && sift_derived_get(previous, pos, &r)->link.src_gen == desc->part_gen &&
		r.link.derived_gen != 0 && !(r.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV)) &&
		r.link.src_ndead > 0 && !(r.link.flags & SIFT_DERIVED_UNSETTLED_DV))
	{
		if (by_granule)
		{
			DvPayloadCacheEntry *ce = dv_payload_cache_get(&payload_cache, index, &r);

			prior_dv = sift_preagg_packed_dv(index, &r, ce->dpart, bpart->hdr.ngranules, bpart->hdr.nrows, dir);
		}
		else
			prior_dv = sift_preagg_cd_part_dv(index, &r, dir, ng);
	}
	while (sift_derived_next_record(previous, desc->part_gen, &pos, &r))
	{
		const uint32 start = by_granule ? r.granule : 0;
		const uint32 span = by_granule ? sift_derived_granule_span(&r) : ng;
		const uint32 stop = Min(start + span, ng);
		const bool	batch_dv = (r.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
		const SiftDv *reuse_dv;
		DvPayloadCacheEntry *ce = NULL;
		bool		dicts_ok;

		if (start > covered)
		{
			mark_range(dirty_bits, covered, start - covered);
			*reasons |= SIFT_DREBUILD_DICT_OR_META;
		}
		if (r.link.derived_gen == 0 || (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
		{
			mark_range(dirty_bits, start, stop - start);
			*reasons |= SIFT_DREBUILD_DICT_OR_META;
			covered = stop;
			if (!by_granule)
				break;
			continue;
		}
		if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF)
			dicts_ok = (local == NULL);
		else if (!dicts_need_dpart(&r, spec, local))
			dicts_ok = true;
		else
		{
			ce = dv_payload_cache_get(&payload_cache, index, &r);
			if (!ce->dicts_checked)
			{
				ce->dicts_ok = sift_preagg_dicts_match(index, &r, ce->dpart, spec, local, dicts);
				ce->dicts_checked = true;
			}
			dicts_ok = ce->dicts_ok;
		}
		if (!dicts_ok)
		{
			mark_range(dirty_bits, start, stop - start);
			*reasons |= SIFT_DREBUILD_DICT_OR_META;
			covered = stop;
			if (!by_granule)
				break;
			continue;
		}
		if (batch_dv && !unsettled && !(r.link.flags & SIFT_DERIVED_UNSETTLED_DV) &&
			r.link.src_dv_gen == (has_dv ? desc->dv_gen : 0) && r.link.src_ndead == desc->ndead)
		{
			covered = stop;
			if (!by_granule)
				break;
			continue;
		}
		if (batch_dv && !unsettled && !(r.link.flags & SIFT_DERIVED_UNSETTLED_DV) &&
			r.link.src_dv_gen <= (has_dv ? desc->dv_gen : 0) && r.part.ndead > 0)
		{
			uint64		cur_slice_ndead = 0;

			for (uint32 g = start; g < stop; g++)
			{
				const SiftDvGran *dg = cur_dv != NULL ? sift_dv_granule(cur_dv, g) : NULL;

				if (dg != NULL)
					cur_slice_ndead += (uint64) dg->ndead;
			}
			if (cur_slice_ndead == r.part.ndead)
			{
				covered = stop;
				if (!by_granule)
					break;
				continue;
			}
			if (stop - start == 1 && spec->predicate == NIL)
			{
				mark_bit(dirty_bits, start);
				*reasons |= SIFT_DREBUILD_DV;
				covered = stop;
				if (!by_granule)
					break;
				continue;
			}
		}
		if (!batch_dv)
			reuse_dv = prior_dv;
		else if (r.link.src_ndead == 0 || (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0)
			reuse_dv = NULL;
		else
		{
			if (ce == NULL)
				ce = dv_payload_cache_get(&payload_cache, index, &r);
			if (!ce->dv_loaded)
			{
				ce->dv = sift_preagg_packed_dv(index, &r, ce->dpart, ce->dpart->hdr.ngranules, ce->dpart->hdr.nrows,
											   dir + sift_derived_payload_base_granule(&r));
				ce->dv_loaded = true;
			}
			reuse_dv = ce->dv;
		}
		for (uint32 g = start; g < stop; g++)
		{
			const uint32 pslot = sift_derived_payload_slot(&r, g);
			bool		dv_clean = true;

			if (!batch_dv && reuse_dv != NULL &&
				sift_dv_granule(reuse_dv, g) != NULL && sift_dv_granule(reuse_dv, g)->ndead > 0)
				dv_clean = false;
			else if (!sift_dv_granule_equal(reuse_dv, batch_dv ? pslot : g, cur_dv, g))
			{
				dv_clean = false;
				if (!unsettled && spec->predicate != NIL && cur_dv != NULL && heap != NULL)
				{
					if (gran_cx == NULL)
					{
						predicate = sift_derived_predicate_begin(heap, spec->predicate);
						pred_input.predicate = &predicate;
						pred_want = palloc0_array(bool, spec->plan.ncols);
						sift_preagg_want_predicate(&pred_input, pred_want);
						pred_phys = sift_preagg_physical_columns(&pred_input, pred_want);
						gran_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived plan dv predicate");
					}
					dv_clean = sift_preagg_dv_diff_excluded(&pred_input, &dir[g], g, reuse_dv,
															batch_dv ? pslot : g, cur_dv,
															pred_want, pred_phys, gran_cx);
				}
			}
			if (!dv_clean)
			{
				mark_bit(dirty_bits, g);
				*reasons |= unsettled ? SIFT_DREBUILD_UNSETTLED_DV : SIFT_DREBUILD_DV;
			}
		}
		covered = stop;
		if (!by_granule)
			break;
	}
	if (gran_cx != NULL)
		MemoryContextDelete(gran_cx);
	sift_derived_predicate_end(&predicate);
	if (covered < ng)
	{
		mark_range(dirty_bits, covered, ng - covered);
		*reasons |= SIFT_DREBUILD_DICT_OR_META;
	}
}

bool
sift_derived_records_unsettled_carry_ok(const SiftDerivedLedger *previous, uint64 src_gen, bool by_granule)
{
	int			pos = previous != NULL ? sift_derived_lower(previous, src_gen) : 0;
	SiftDerivedRecord r;
	bool		any = false;

	if (previous == NULL)
		return false;
	while (sift_derived_next_record(previous, src_gen, &pos, &r))
	{
		any = true;
		if ((r.link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_CD)) != 0)
			return false;
		if (by_granule && (r.part.ngranules == 0 || sift_derived_payload_range(&r).len == 0))
			return false;
		/* Any record with a settled DV may store SEC_DELVEC, which cannot be tagged unsettled. */
		if (r.link.src_dv_gen != 0 && !(r.link.flags & SIFT_DERIVED_UNSETTLED_DV))
			return false;
		if (!by_granule)
			break;
	}
	return any;
}

static bool
can_unsettled_carry(const SiftPreaggIndexSpec *preagg, const SiftDerivedSourcePart *source,
					const SiftDerivedLedger *previous, const SiftDerivedRecord *old,
					bool by_granule, bool covered, bool lookup_current, bool allow_reuse)
{
	const bool	has_dv = source->part.dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(source->part.flags & SIFT_PART_FLAG_DV_SETTLED);

	if (!allow_reuse || preagg == NULL || !unsettled || source->patched || old == NULL || !covered || !lookup_current)
		return false;
	return sift_derived_records_unsettled_carry_ok(previous, source->part.part_gen, by_granule);
}

static bool
part_has_batch_cd(const SiftDerivedLedger *previous, uint64 gen)
{
	int			pos = previous != NULL ? sift_derived_lower(previous, gen) : 0;
	SiftDerivedRecord item;

	if (previous == NULL)
		return false;
	while (sift_derived_next_record(previous, gen, &pos, &item))
		if ((item.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
			return true;
	return false;
}

static void
plan_set_full_part(SiftDerivedPartPlan *pp, const SiftDerivedSourcePart *source,
				   const SiftDerivedRecord *old, uint32 ng, uint64 *dirty_bits)
{
	if (dirty_bits != NULL)
		pfree(dirty_bits);
	pp->dirty_granules = ng;
	if (old == NULL)
		pp->dirty_rows = source->part.nrows;
	else
	{
		const uint64 dead_delta = source->part.ndead > old->link.src_ndead ?
			source->part.ndead - old->link.src_ndead :
			old->link.src_ndead - source->part.ndead;
		const bool	has_non_dead = pp->lookup_dirty_granules > 0 ||
			(pp->rebuild_reasons & (SIFT_DREBUILD_LOOKUP | SIFT_DREBUILD_DICT_OR_META)) != 0 ||
			(source->part.ndead == 0 && (source->patched || (pp->rebuild_reasons & SIFT_DREBUILD_COL_DELTA) != 0));

		pp->dirty_rows = sift_derived_dirty_rows(dead_delta > 0 ? dead_delta : source->part.ndead, source->part.nrows, has_non_dead);
	}
	pp->candidate_rows = source->part.nrows;
	pp->candidate_bytes = source->part.nbytes;
	pp->est_rewrite_bytes = source->part.nbytes;
	pp->rebuild_reasons |= old == NULL ? SIFT_DREBUILD_NEW_PART : SIFT_DREBUILD_FULL_PART;
}

bool
sift_derived_epochs_sufficient(Relation index, const SiftDerivedOps *ops,
							   const SiftColMetaPageData *meta, const SiftDerivedLedger *ledger)
{
	const SiftPreaggIndexOptions *opts = (const SiftPreaggIndexOptions *) index->rd_options;

	if (ledger->header.derived_state != SIFT_DERIVED_READY)
		return false;
	if (ops->kind == SIFT_AM_PREAGG && ops->check_source != NULL && opts && opts->list_lookup)
		return sift_preagg_certified_lookup_current(index, meta, ledger);
	return true;
}

bool
sift_derived_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops, const SiftDerivedLedger *ledger,
							const SiftDerivedSourcePart *source, const SiftDerivedRecord *old,
							const SiftDerivedBase *cd_base, const SiftPlanSnapshot *plan, const void *spec)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_source_current_visits, count));
	uint32		covered;
	bool		validated = false;
	bool		has_cd = source->patched;

	if (old && ledger->validated.count && ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS &&
		(ledger->resume.src_gen != 0 || ledger->validated.count <= (uint32) ledger->n))
	{
		const SiftDerivedEpoch key = {.src_gen = source->part.part_gen, .part_id = source->part_id};
		const SiftDerivedEpoch *e = bsearch(&key, ledger->epochs, ledger->validated.count,
											sizeof(key), sift_derived_epoch_cmp);

		validated = e && e->dv_gen == (BlockNumberIsValid(source->part.dv_blk) ? source->part.dv_gen : 0) &&
			e->ndead == source->part.ndead && e->settled == ((source->part.flags & SIFT_PART_FLAG_DV_SETTLED) != 0);
	}
	if (validated && !has_cd && !ledger->has_batch_cd && sift_derived_epochs_sufficient(index, ops, NULL, ledger))
		return true;
	if ((!validated && !ops->reuse_part(index, source, old)) ||
		(ops->check_source != NULL && !ops->check_source(index, base, old, ledger->verdict)))
		return false;
	has_cd |= (old->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		return !has_cd || ops->kind != SIFT_AM_PREAGG ||
			((old->link.flags & SIFT_DERIVED_SRC_PATCHED) != 0 && source->patched &&
			 cd_base != NULL && cd_base->store != NULL &&
			 cd_base->store->host->host_kind == SIFT_F2_HOST_TABLE &&
			 sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL) ||
			sift_preagg_cd_source_current(index, cd_base, spec, plan, ledger, source);
	covered = sift_derived_granule_span(old);
	for (int i = sift_derived_lower(ledger, old->link.src_gen) + 1; i < ledger->n; i++)
	{
		SiftDerivedRecord item;
		const SiftDerivedRecord *r = sift_derived_get(ledger, i, &item);

		if (r->link.src_gen != old->link.src_gen)
			break;
		if ((!validated && !ops->reuse_part(index, source, r)) ||
			(ops->check_source != NULL && !ops->check_source(index, base, r, ledger->verdict)))
			return false;
		has_cd |= (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
		covered += sift_derived_granule_span(r);
	}
	if (covered != source->part.ngranules)
		return false;
	return !has_cd || ops->kind != SIFT_AM_PREAGG ||
		sift_preagg_cd_source_current(index, cd_base, spec, plan, ledger, source);
}

#ifdef SIFT_TESTING
bool		sift_test_derived_change_audit = false;
#endif

/* A source whose epoch did not change since the last complete refresh is current without a check; the audit runs the check it skips */
bool
sift_derived_source_checked(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops, const SiftDerivedLedger *ledger,
							const SiftDerivedSourcePart *source, const SiftDerivedRecord *old,
							const SiftDerivedBase *cd_base, const SiftPlanSnapshot *plan, const void *spec)
{
	if (!source->unchanged)
		return sift_derived_source_current(index, base, ops, ledger, source, old, cd_base, plan, spec);
#ifdef SIFT_TESTING
	SIFT_INVARIANT(!sift_test_derived_change_audit || sift_derived_source_current(index, base, ops, ledger, source, old, cd_base, plan, spec),
				   "sift: a derived refresh took part " UINT64_FORMAT " of partition %u for unchanged, and it changed",
				   source->part.part_gen, source->part_id);
#endif
	return true;
}

static void
plan_one_part(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops,
			  const SiftDerivedOps *base_ops, const SiftPreaggIndexSpec *preagg,
			  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
			  SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
			  SiftLookupPlanCtx *lctx, SiftPlanBudget *budget,
			  const SiftDerivedSourcePart *source, bool allow_reuse, bool for_health,
			  bool note_stats, bool by_granule, SiftDerivedResumeCursor cursor,
			  bool defer_by_cursor, SiftDerivedPartPlan *pp, int *matched_gens)
{
	const uint64 gen = source->part.part_gen;
	const uint32 ng = Max(source->part.ngranules, 1U);
	const uint32 nwords = (ng + 63) / 64;
	const bool	has_dv = source->part.dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(source->part.flags & SIFT_PART_FLAG_DV_SETTLED);
	const SiftDerivedRecord *old = previous != NULL ? sift_derived_record(previous, gen) : NULL;
	const bool	covered = previous == NULL || previous->header.link_mode != SIFT_DERIVED_GRANULE_LINKS ||
		(old != NULL && sift_derived_granule_span(old) > 0);
	bool		base_current;
	bool		lookup_current = true;
	uint64	   *dirty_bits = NULL;
	SiftLookupPartImpact limpact = {0};

	memset(pp, 0, sizeof(*pp));
	pp->source = *source;
	pp->has_old = old != NULL;
	pp->covered = covered;
	pp->ngranules = ng;
	if (old != NULL)
		(*matched_gens)++;
	(void) sift_plan_budget_charge(budget, sizeof(SiftDerivedRecord));
	base_current = allow_reuse && old != NULL && covered &&
		sift_derived_source_checked(index, lookup_view != NULL ? NULL : base, base_ops,
									previous, source, old, base, plan, preagg);
	if (defer_by_cursor)
	{
		if (base_current && (lookup_view == NULL || (lctx != NULL && lctx->cert_all_clean)))
		{
			pp->reuse = true;
			pp->source.reuse = true;
			return;
		}
		pp->dirty_granules = ng;
		pp->candidate_rows = source->part.nrows;
		pp->candidate_bytes = source->part.nbytes;
		pp->est_rewrite_bytes = source->part.nbytes;
		pp->rebuild_reasons |= old == NULL ? SIFT_DREBUILD_NEW_PART : SIFT_DREBUILD_FULL_PART;
		return;
	}
	if (lookup_view != NULL && preagg != NULL && old != NULL && covered && allow_reuse)
	{
		dirty_bits = palloc0_array(uint64, nwords);
		lookup_current = sift_preagg_validate_lookup(index, base, preagg, source, previous,
													 lookup_view, verdict, lctx, note_stats,
													 dirty_bits, &limpact);
		pp->lookup_kinds = limpact.kinds;
		if (!lookup_current)
		{
			pp->lookup_dirty_granules = limpact.dirty_granules;
			pp->rebuild_reasons |= SIFT_DREBUILD_LOOKUP;
		}
	}
	if (base_current && lookup_current)
	{
		pp->reuse = true;
		pp->source.reuse = true;
		if (dirty_bits != NULL)
			pfree(dirty_bits);
		return;
	}
	if (can_unsettled_carry(preagg, source, previous, old, by_granule, covered, lookup_current, allow_reuse))
	{
		pp->unsettled_carry = true;
		pp->defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
		if (dirty_bits != NULL)
			pfree(dirty_bits);
		return;
	}
	if (ops->merge_part != NULL && old == NULL && check_part_lineage(base->rel, source, previous, by_granule))
	{
		pp->has_lineage = true;
		pp->rebuild_reasons |= SIFT_DREBUILD_LINEAGE;
		pp->dirty_granules = 0;
		pp->est_rewrite_bytes = source->part.nbytes;
		if (dirty_bits != NULL)
			pfree(dirty_bits);
		return;
	}
	if (preagg != NULL && old != NULL && covered && allow_reuse &&
		(by_granule || (old->link.flags & SIFT_DERIVED_PART_PARTIALS) ||
		 (!by_granule && preagg->lookup.decl == NULL && !source->patched && has_dv && !unsettled)))
	{
		MemoryContext outer = CurrentMemoryContext;
		MemoryContext tmp = sift_mem_allocset_create(outer, "sift derived part plan");
		SiftPart   *bpart;
		const SiftGranuleDesc *dir;
		uint32		dg = 0;
		uint64		cand_rows = 0;
		uint64		cand_bytes = 0;
		uint64		payload_bytes;
		const uint32 g_start = (!for_health && cursor.src_gen == gen && cursor.granule > 0 && cursor.granule < ng) ?
			cursor.granule : 0;

		if (dirty_bits == NULL)
			dirty_bits = palloc0_array(uint64, nwords);
		MemoryContextSwitchTo(tmp);
		bpart = sift_part_open_desc(base->rel, &source->part, source->part_id);
		dir = sift_part_granule_dir(base->rel, bpart);
		(void) sift_plan_budget_charge(budget, (uint64) ng * sizeof(SiftGranuleDesc) + BLCKSZ);
		if (!base_current)
		{
			diff_preagg_dv_bits(heap, index, base, preagg, source, previous, bpart, dir, ng,
								by_granule, dirty_bits, &pp->rebuild_reasons);
			if (source->patched || part_has_batch_cd(previous, gen))
			{
				if (sift_preagg_cd_dirty_granules(index, base, preagg, plan, previous, source, dirty_bits) > 0)
					pp->rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
			}
		}
		for (uint32 g = g_start; g < ng; g++)
		{
			if (test_bit(dirty_bits, g))
			{
				dg++;
				cand_rows += dir[g].nrows;
				cand_bytes += dir[g].data_len;
			}
		}
		MemoryContextSwitchTo(outer);
		MemoryContextDelete(tmp);
		if (dg == 0 && g_start == 0)
		{
			if (!base_current && lookup_current && pp->rebuild_reasons == 0)
			{
				pp->reuse = true;
				pp->source.reuse = true;
				pfree(dirty_bits);
				return;
			}
			mark_range(dirty_bits, 0, ng);
			dg = ng;
			cand_rows = source->part.nrows;
			cand_bytes = source->part.nbytes;
			pp->rebuild_reasons |= SIFT_DREBUILD_DICT_OR_META;
		}
		payload_bytes = ledger_part_bytes(previous, gen);
		if (payload_bytes == 0)
			payload_bytes = source->part.nbytes;
		pp->dirty_bits = dirty_bits;
		pp->nwords = nwords;
		pp->dirty_granules = dg;
		{
			const uint64 dead_delta = source->part.ndead > old->link.src_ndead ?
				source->part.ndead - old->link.src_ndead :
				old->link.src_ndead - source->part.ndead;
			const bool	has_non_dead = pp->lookup_dirty_granules > 0 ||
				(pp->rebuild_reasons & (SIFT_DREBUILD_LOOKUP | SIFT_DREBUILD_DICT_OR_META)) != 0 ||
				(source->part.ndead == 0 && (pp->rebuild_reasons & SIFT_DREBUILD_COL_DELTA) != 0);

			pp->dirty_rows = sift_derived_dirty_rows(dead_delta > 0 ? dead_delta : source->part.ndead, cand_rows, has_non_dead);
		}
		pp->candidate_rows = cand_rows;
		pp->candidate_bytes = cand_bytes;
		pp->est_rewrite_bytes = (payload_bytes * dg + ng - 1) / ng;
		return;
	}
	plan_set_full_part(pp, source, old, ng, dirty_bits);
	if (source->patched)
		pp->rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
	if (has_dv)
		pp->rebuild_reasons |= unsettled ? SIFT_DREBUILD_UNSETTLED_DV : SIFT_DREBUILD_DV;
}

static void
plan_accum_part(SiftDerivedDirtyPlan *out, SiftDerivedPartPlan *pp,
				bool for_health, bool before, bool after)
{
	out->total_rows += pp->source.part.nrows;
	out->lookup_kinds |= pp->lookup_kinds;
	if (pp->lookup_dirty_granules > 0)
	{
		out->lookup_dirty_parts++;
		out->lookup_dirty_granules += pp->lookup_dirty_granules;
	}
	out->defer_reasons |= pp->defer_reasons;
	if (!pp->reuse)
	{
		if (!pp->unsettled_carry)
			out->dirty_parts++;
		out->dirty_rows += pp->dirty_rows;
		out->candidate_granules += pp->dirty_granules;
		out->candidate_rows += pp->candidate_rows;
		out->candidate_bytes += pp->candidate_bytes;
		out->est_rewrite_bytes += pp->est_rewrite_bytes;
		out->admit_bytes += sift_derived_part_admit_bytes(pp);
		out->rebuild_reasons |= pp->rebuild_reasons;
		if (!for_health && !pp->unsettled_carry)
		{
			pp->before_cursor = before;
			pp->after_target = after;
			if (before || after)
			{
				pp->defer_reasons |= SIFT_DDEFER_CURSOR;
				out->defer_reasons |= SIFT_DDEFER_CURSOR;
			}
			else
				out->has_work_after = true;
		}
	}
}

static bool
plan_budget_full(const SiftDerivedDirtyPlan *out, const SiftPlanBudget *budget,
				 uint64 scan_cap, bool for_health, int in_window_done)
{
	if (for_health || in_window_done == 0 || !out->has_work_after)
		return false;
	if (budget != NULL && budget->exhausted)
		return true;
	if (scan_cap > 0 && scan_cap < UINT64_MAX && out->candidate_bytes >= scan_cap)
		return true;
	return sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget());
}

static bool
plan_defer_budget_part(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *base_ops,
					   const SiftPreaggIndexSpec *preagg, const SiftDerivedLedger *previous,
					   const SiftPlanSnapshot *plan, SiftDerivedListBuildView *lookup_view,
					   SiftLookupPlanCtx *lctx, const SiftDerivedSourcePart *source,
					   bool allow_reuse, SiftDerivedPartPlan *pp, SiftDerivedDirtyPlan *out,
					   int *matched_gens)
{
	const uint64 gen = source->part.part_gen;
	const SiftDerivedRecord *old = previous != NULL ? sift_derived_record(previous, gen) : NULL;
	const bool	covered = previous == NULL || previous->header.link_mode != SIFT_DERIVED_GRANULE_LINKS ||
		(old != NULL && sift_derived_granule_span(old) > 0);
	const bool	base_current = allow_reuse && old != NULL && covered &&
		sift_derived_source_checked(index, lookup_view != NULL ? NULL : base, base_ops,
									previous, source, old, base, plan, preagg);

	memset(pp, 0, sizeof(*pp));
	pp->source = *source;
	pp->has_old = old != NULL;
	pp->covered = covered;
	pp->ngranules = Max(source->part.ngranules, 1U);
	if (old != NULL)
		(*matched_gens)++;
	out->total_rows += source->part.nrows;
	if (base_current && (lookup_view == NULL || (lctx != NULL && lctx->cert_all_clean)))
	{
		pp->reuse = true;
		pp->source.reuse = true;
		return false;
	}
	pp->budget_deferred = true;
	pp->defer_reasons = SIFT_DDEFER_BUDGET;
	out->defer_reasons |= SIFT_DDEFER_BUDGET;
	return true;
}

static void
plan_step_part(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops,
			   const SiftDerivedOps *base_ops, const SiftPreaggIndexSpec *preagg,
			   const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
			   SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
			   SiftLookupPlanCtx *lctx, SiftPlanBudget *budget,
			   const SiftDerivedSourcePart *source, bool allow_reuse, bool for_health,
			   bool note_stats, bool by_granule, SiftDerivedResumeCursor cursor,
			   uint64 scan_cap, bool before, bool after, SiftDerivedPartPlan *pp,
			   SiftDerivedDirtyPlan *out, int *matched_gens, int *in_window_done)
{
	if (!before && !after && plan_budget_full(out, budget, scan_cap, for_health, *in_window_done))
	{
		if (plan_defer_budget_part(index, base, base_ops, preagg, previous, plan, lookup_view,
								   lctx, source, allow_reuse, pp, out, matched_gens))
			out->plan_budget_deferred = true;
		return;
	}
	plan_one_part(heap, index, base, ops, base_ops, preagg, previous, plan,
				  lookup_view, verdict, lctx, budget, source, allow_reuse, for_health,
				  note_stats, by_granule, cursor, before || after, pp, matched_gens);
	if (!before && !after)
	{
		(*in_window_done)++;
		out->last_planned_gen = source->part.part_gen;
	}
	plan_accum_part(out, pp, for_health, before, after);
}

void
sift_derived_dirty_plan_build(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftDerivedOps *ops, const void *spec,
							  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
							  SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
							  const SiftDerivedSourcePart *sources, int nsources,
							  bool allow_reuse, bool for_health, bool note_stats,
							  SiftDerivedResumeCursor cursor, uint64 scan_cap, SiftDerivedDirtyPlan *out)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx = sift_mem_allocset_create(outer, "sift derived dirty plan");
	const SiftPreaggIndexSpec *preagg = ops->kind == SIFT_AM_PREAGG ? spec : NULL;
	const bool	by_granule = preagg != NULL && (preagg->granularity == SIFT_PREAGG_GRANULE || preagg->lookup.decl != NULL ||
		(previous != NULL && previous->header.link_mode == SIFT_DERIVED_GRANULE_LINKS));
	SiftDerivedOps base_ops = *ops;
	SiftDerivedSourcePart *enum_sources = NULL;
	SiftPlanBudget budget = {.cap = (!for_health && sift_maint_step_active() && scan_cap > 0 && scan_cap < UINT64_MAX) ?
		Max(scan_cap, UINT64CONST(256) * 1024) : 0};
	SiftLookupPlanCtx lctx = {0};
	int			n = nsources;
	int			matched_gens = 0;
	int			in_window_done = 0;

	memset(out, 0, sizeof(*out));
#ifdef SIFT_TESTING
	sift_test_dirty_plan_builds++;
#endif
	out->cx = cx;
	out->cursor = cursor;
	if (lookup_view != NULL)
		base_ops.check_source = NULL;
	MemoryContextSwitchTo(cx);
	if (sources == NULL)
	{
		uint64		att_bloom = 0;
		SiftTblVis	vis;
		int			cap = 0;

		if (preagg != NULL && sift_derived_track_col_delta(ops))
		{
			Snapshot	snap = sift_vacuum_maint_snap(true);

			if (snap != NULL)
			{
				att_bloom = sift_derived_col_delta_bloom(ops, preagg);
				sift_tbl_f2_vis_begin(&vis, base->rel, snap);
			}
		}
		sift_plan_ensure_inputs(base->rel, &plan, cx, att_bloom);
		for (int i = 0; i < plan->npartitions; i++)
			for (int j = 0; j < plan->partlists[i].nparts; j++)
				if (plan->partlists[i].parts[j].level > 0)
					cap++;
		n = 0;
		enum_sources = palloc_array(SiftDerivedSourcePart, Max(cap, 1));
		for (int i = 0; i < plan->npartitions; i++)
			for (int j = 0; j < plan->partlists[i].nparts; j++)
			{
				const SiftPartDesc *part = &plan->partlists[i].parts[j];

				if (part->level == 0)
					continue;
				enum_sources[n] = sift_derived_source_part(base->rel, plan, i, part, att_bloom, &vis);
				(void) sift_dv_refresh_desc(base->rel, &enum_sources[n].part);
				n++;
			}
		sources = enum_sources;
	}
	out->nparts = n;
	out->parts = palloc0_array(SiftDerivedPartPlan, Max(n, 1));
	if (!for_health && n > 0)
	{
		out->target_gen = sift_derived_cursor_target(&cursor);
		if (out->target_gen == 0)
			out->target_gen = sources[n - 1].part.part_gen;
	}
	if (lookup_view != NULL && preagg != NULL && previous != NULL && allow_reuse)
		sift_lookup_plan_ctx_init(&lctx, index, preagg, previous, lookup_view, verdict, cx, &budget);
	for (int i = 0; i < n; i++)
	{
		SiftDerivedPartPlan *pp = &out->parts[i];
		const bool	before = !for_health && sift_derived_cursor_before(&cursor, sources[i].part.part_gen);
		const bool	after = !for_health && sift_derived_cursor_after_target(out->target_gen, sources[i].part.part_gen);

		plan_step_part(heap, index, base, ops, &base_ops, preagg, previous, plan,
					   lookup_view, verdict, &lctx, &budget, &sources[i], allow_reuse, for_health,
					   note_stats, by_granule, cursor, scan_cap, before, after, pp,
					   out, &matched_gens, &in_window_done);
	}
	if (!for_health && !out->has_work_after && !out->plan_budget_deferred && cursor.src_gen != 0)
	{
		cursor = (SiftDerivedResumeCursor) {0};
		matched_gens = 0;
		in_window_done = 0;
		out->total_rows = out->dirty_parts = out->candidate_granules = 0;
		out->candidate_rows = out->candidate_bytes = out->est_rewrite_bytes = out->admit_bytes = 0;
		out->lookup_dirty_parts = out->lookup_dirty_granules = 0;
		out->lookup_kinds = 0;
		out->rebuild_reasons = out->defer_reasons = 0;
		out->has_work_after = false;
		out->plan_budget_deferred = false;
		out->last_planned_gen = 0;
		out->cursor = cursor;
		out->target_gen = n > 0 ? sources[n - 1].part.part_gen : 0;
		for (int i = 0; i < n; i++)
		{
			SiftDerivedPartPlan *pp = &out->parts[i];

			if (!pp->before_cursor && !pp->after_target)
			{
				if (pp->has_old)
					matched_gens++;
				plan_accum_part(out, pp, false, false, false);
				continue;
			}
			if (pp->dirty_bits != NULL)
				pfree(pp->dirty_bits);
			plan_step_part(heap, index, base, ops, &base_ops, preagg, previous, plan,
						   lookup_view, verdict, &lctx, &budget, &sources[i], allow_reuse, for_health,
						   note_stats, by_granule, cursor, scan_cap, false, false, pp,
						   out, &matched_gens, &in_window_done);
		}
	}
	sift_lookup_plan_ctx_end(&lctx);
	if (for_health && allow_reuse && previous != NULL && out->dirty_parts == 0)
	{
		const int	prev_gens = sift_derived_ledger_gens(previous);

		if (prev_gens > matched_gens)
		{
			out->dirty_parts = (uint64) (prev_gens - matched_gens);
			out->candidate_granules = (uint64) (prev_gens - matched_gens);
		}
	}
	MemoryContextSwitchTo(outer);
}

void
sift_derived_plan_from_sorted(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftDerivedOps *ops, const void *spec,
							  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
							  SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
							  SiftBlockSort *sorted, SiftDerivedResumeCursor cursor,
							  uint64 scan_cap, SiftDerivedDirtyPlan *out)
{
	SiftDerivedSourcePart *raw = NULL;
	const uint8 *data;
	uint32		len;
	int			n = 0, cap = 0;

	while (sift_bsort_next_raw(sorted, &data, &len))
	{
		if (n == cap)
		{
			const int	max_cap = (int) (MaxAllocSize / sizeof(SiftDerivedSourcePart));

			cap = Min(Max(cap * 2, 16), max_cap);
			raw = raw ? repalloc_array(raw, SiftDerivedSourcePart, cap) :
				palloc_array(SiftDerivedSourcePart, cap);
		}
		memcpy(&raw[n], data, sizeof(SiftDerivedSourcePart));
		n++;
	}
	sift_bsort_end(sorted);
	sift_derived_dirty_plan_build(heap, index, base, ops, spec, previous, plan,
								  lookup_view, verdict, raw, n,
								  previous != NULL, false, true, cursor, scan_cap, out);
	if (raw != NULL)
		pfree(raw);
}

void
sift_derived_report_telemetry(const SiftDerivedDirtyPlan *dplan, const SiftDerivedBuild *build,
							  uint16 defer_reasons)
{
	const SiftRefreshTelemetry telemetry = {
		.candidate_granules = dplan != NULL ? (uint32) Min(dplan->candidate_granules, PG_UINT32_MAX) : 0,
		.decoded_granules = build != NULL ? (uint32) Min(build->granules_read, PG_UINT32_MAX) : 0,
		.candidate_rows = dplan != NULL ? dplan->candidate_rows : 0,
		.candidate_bytes = dplan != NULL ? dplan->candidate_bytes : 0,
		.decoded_bytes = build != NULL ? build->scanned_bytes : 0,
		.unique_written_bytes = build != NULL ? build->written_bytes : 0,
		.rebuild_reasons = dplan != NULL ? dplan->rebuild_reasons : 0,
		.defer_reasons = (uint16) ((dplan != NULL ? dplan->defer_reasons : 0) | defer_reasons)
	};

	sift_progress_build_refresh(&telemetry);
}

void
sift_derived_dirty_plan_free(SiftDerivedDirtyPlan *plan)
{
	if (plan != NULL && plan->cx != NULL)
	{
		MemoryContextDelete(plan->cx);
		memset(plan, 0, sizeof(*plan));
	}
}


