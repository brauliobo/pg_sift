/*
 * col/f2/derived/dirty_plan.c - single snapshot-bound dirty-range execution plan
 * shared by health/status, serial refresh, parallel refresh, and continuation.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/order/bsort.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/lookup/impact.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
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

static bool
range_has_dirty(const uint64 *bits, uint32 start, uint32 span)
{
	for (uint32 g = start; g < start + span; g++)
		if (test_bit(bits, g))
			return true;
	return false;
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
check_part_lineage(Relation base_rel, const SiftDerivedSourcePart *s, const SiftDerivedLedger *previous)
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

static void
diff_preagg_dv_bits(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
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
		r.link.derived_gen != 0 && !(r.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV)))
	{
		if (by_granule)
		{
			SiftPart   *dpart = sift_part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID);

			prior_dv = sift_preagg_packed_dv(index, &r, dpart, bpart->hdr.ngranules, bpart->hdr.nrows, dir);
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
		SiftPart   *dpart;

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
		dpart = sift_part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID);
		if (!sift_preagg_dicts_match(index, &r, dpart, spec, local, dicts))
		{
			mark_range(dirty_bits, start, stop - start);
			*reasons |= SIFT_DREBUILD_DICT_OR_META;
			covered = stop;
			if (!by_granule)
				break;
			continue;
		}
		reuse_dv = batch_dv ?
			sift_preagg_packed_dv(index, &r, dpart, dpart->hdr.ngranules, dpart->hdr.nrows,
								  dir + sift_derived_payload_base_granule(&r)) :
			prior_dv;
		for (uint32 g = start; g < stop; g++)
		{
			const uint32 pslot = sift_derived_payload_slot(&r, g);
			bool		dv_clean = true;

			if (!batch_dv && reuse_dv != NULL &&
				sift_dv_granule(reuse_dv, g) != NULL && sift_dv_granule(reuse_dv, g)->ndead > 0)
				dv_clean = false;
			else if (!sift_dv_granule_equal(reuse_dv, batch_dv ? pslot : g, cur_dv, g))
				dv_clean = false;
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
sift_derived_epochs_sufficient(Relation index, const SiftDerivedOps *ops, const SiftDerivedLinkHeader *header)
{
	const SiftPreaggIndexOptions *opts = (const SiftPreaggIndexOptions *) index->rd_options;

	return header->derived_state == SIFT_DERIVED_READY && !(ops->kind == SIFT_AM_PREAGG && opts && opts->list_lookup);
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
	if (ops->kind == SIFT_AM_PROJ && ledger->header.link_mode == SIFT_DERIVED_MULTI_GEN)
	{
		int			next = sift_derived_lower(ledger, old->link.src_gen) + 1;

		if (next < ledger->n)
		{
			SiftDerivedRecord item;
			const SiftDerivedRecord *r = sift_derived_get(ledger, next, &item);

			if (r->link.src_gen == old->link.src_gen)
				return false;
		}
	}
	if (validated && !has_cd && !ledger->has_batch_cd && sift_derived_epochs_sufficient(index, ops, &ledger->header))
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
plan_one_part(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops,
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
	if (ops->merge_part != NULL && old == NULL && check_part_lineage(base->rel, source, previous))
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
			diff_preagg_dv_bits(index, base, preagg, source, previous, bpart, dir, ng,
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
plan_step_part(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops,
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
	plan_one_part(index, base, ops, base_ops, preagg, previous, plan,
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
sift_derived_dirty_plan_build(Relation heap pg_attribute_unused(), Relation index, const SiftDerivedBase *base,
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
	const bool	by_granule = preagg != NULL && (preagg->granularity == SIFT_PREAGG_GRANULE || preagg->lookup.decl != NULL);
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
				att_bloom = preagg->att_bloom;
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

		plan_step_part(index, base, ops, &base_ops, preagg, previous, plan,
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
			plan_step_part(index, base, ops, &base_ops, preagg, previous, plan,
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

#define PUSH_SPLIT(arr, n, cap, type, val) \
	do { \
		if ((n) == (cap)) { \
			(cap) = Max((cap) * 2, 16); \
			(arr) = (arr) ? repalloc_array((arr), type, (cap)) : palloc_array(type, (cap)); \
		} \
		(arr)[(n)++] = (val); \
	} while (0)

static const SiftDerivedRecord *
split_lineage_clean_rec(const SiftCompactLineageView *lin, const SiftCompactLineageGran *gr,
						uint32 g, const SiftDerivedLedger *previous)
{
	const SiftCompactLineageSrc *src;
	const SiftDerivedRecord *rec;
	SiftDerivedPayloadRange range;
	const uint32 bad_flags = SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV |
		SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_CD |
		SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_LOOKUP_STAMPS;

	if ((gr->flags & SIFT_CLNG_GRAN_EXACT) == 0 ||
		(gr->flags & (SIFT_CLNG_GRAN_DV_EXCISED | SIFT_CLNG_GRAN_FOLDED)) != 0 ||
		gr->src_idx >= lin->hdr.nsources || gr->src_granule != g)
		return NULL;
	src = &lin->sources[gr->src_idx];
	rec = sift_derived_granule_record(previous, src->src_gen, gr->src_granule);
	if (rec == NULL || rec->link.derived_gen == 0 || (rec->link.flags & bad_flags) != 0)
		return NULL;
	if (rec->link.src_dv_gen != src->dv_gen || rec->link.src_ndead != src->ndead)
		return NULL;
	range = sift_derived_payload_range(rec);
	if (range.len == 0 || !sift_derived_range_contains(range, g))
		return NULL;
	return rec;
}

static inline bool
split_lineage_dv_dirty(const SiftDerivedPartPlan *pp, const SiftDv *cur_dv, uint32 g)
{
	return pp->dirty_bits != NULL
		? range_has_dirty(pp->dirty_bits, g, 1)
		: (cur_dv != NULL && sift_dv_granule(cur_dv, g) != NULL &&
		   sift_dv_granule(cur_dv, g)->ndead > 0);
}

static bool
split_lineage_part(Relation base_rel, const SiftDerivedPartPlan *pp, int part_idx,
				   const SiftDerivedLedger *previous, SiftPreaggSplitOut *out)
{
	const SiftPartDesc *desc = &pp->source.part;
	SiftCompactLineageView lin;
	const SiftPart *part;
	const SiftGranuleDesc *dir;
	SiftDv	   *cur_dv = NULL;
	bool		any_carried = false;
	uint32		dirty_start = UINT32_MAX;
	int			saved_carried = out->ncarried;
	int			saved_dirty = out->ndirty;

	if (previous == NULL || previous->n == 0 || pp->source.patched || desc->col_delta_nblocks != 0)
		return false;
	part = sift_part_open_desc(base_rel, desc, pp->source.part_id);
	if (part == NULL || !sift_compact_lineage_read_for_ledger(base_rel, part, previous, &lin))
		return false;
	if (lin.grans == NULL || lin.hdr.ngranules < desc->ngranules)
		return false;
	dir = sift_part_granule_dir(base_rel, (SiftPart *) part);
	if (desc->dv_blk != InvalidBlockNumber && pp->dirty_bits == NULL)
	{
		uint16	   *grows = palloc_array(uint16, Max(desc->ngranules, 1U));

		for (uint32 g = 0; g < desc->ngranules; g++)
			grows[g] = dir[g].nrows;
		cur_dv = sift_dv_read(base_rel, desc, pp->source.part_id, grows);
		pfree(grows);
		if (cur_dv == NULL)
			return false;
	}
	for (uint32 g = 0; g < desc->ngranules;)
	{
		const SiftCompactLineageGran *gr = &lin.grans[g];
		const SiftDerivedRecord *rec = split_lineage_dv_dirty(pp, cur_dv, g)
			? NULL : split_lineage_clean_rec(&lin, gr, g, previous);
		uint32		span = 1;
		bool		carried = false;

		if (rec != NULL)
		{
			const SiftDerivedPayloadRange range = sift_derived_payload_range(rec);
			const uint32 max_sub = Min(sift_derived_range_end(range) - g, desc->ngranules - g);
			SiftDerivedRecord kept = *rec;

			while (span < max_sub &&
				   !split_lineage_dv_dirty(pp, cur_dv, g + span) &&
				   lin.grans[g + span].src_idx == gr->src_idx &&
				   split_lineage_clean_rec(&lin, &lin.grans[g + span], g + span, previous) == rec)
				span++;
			kept.link.src_gen = desc->part_gen;
			kept.link.src_dv_gen = 0;
			kept.link.src_ndead = 0;
			kept.link.flags &= ~(SIFT_DERIVED_RETAINED | SIFT_DERIVED_UNSETTLED_DV |
								 SIFT_DERIVED_BATCH_DV | SIFT_DERIVED_BATCH_CD);
			if (g != range.logical_start || span != range.len)
			{
				uint64		rows = 0;

				for (uint32 k = g; k < g + span; k++)
					rows += dir[k].nrows;
				kept.part.nrows = rows;
				carried = sift_derived_range_slice(&kept, g, span, false);
			}
			else
				carried = true;
			if (carried)
			{
				if (dirty_start != UINT32_MAX)
				{
					PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
							   ((SiftPreaggDirtyRange) {part_idx, dirty_start, g, -1}));
					dirty_start = UINT32_MAX;
				}
				PUSH_SPLIT(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
				any_carried = true;
			}
		}
		if (!carried && dirty_start == UINT32_MAX)
			dirty_start = g;
		g += span;
	}
	if (!any_carried)
	{
		out->ncarried = saved_carried;
		out->ndirty = saved_dirty;
		return false;
	}
	if (dirty_start != UINT32_MAX)
		PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
				   ((SiftPreaggDirtyRange) {part_idx, dirty_start, desc->ngranules, -1}));
	return true;
}

void
sift_derived_split_dirty_part(Relation base_rel, const SiftDerivedPartPlan *pp, int part_idx,
							  const SiftDerivedLedger *previous, SiftPreaggSplitOut *out)
{
	const SiftPartDesc *desc = &pp->source.part;
	const bool	has_dv = desc->dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(desc->flags & SIFT_PART_FLAG_DV_SETTLED);
	SiftDerivedRangeIter it;
	uint32		covered = 0;

	sift_derived_range_iter_init(&it, previous, desc->part_gen);
	if (previous == NULL || pp->dirty_bits == NULL || !sift_derived_range_iter_next(&it))
	{
		if (split_lineage_part(base_rel, pp, part_idx, previous, out))
			return;
		PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
				   ((SiftPreaggDirtyRange) {part_idx, 0, desc->ngranules, -1}));
		return;
	}
	do
	{
		const SiftDerivedPayloadRange pr = it.range;
		const uint32 end = sift_derived_range_end(pr);

		if (pr.logical_start > covered)
			PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
					   ((SiftPreaggDirtyRange) {part_idx, covered, pr.logical_start, -1}));
		if (pr.payload_id != 0 && !(it.record.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
			end <= desc->ngranules && !range_has_dirty(pp->dirty_bits, pr.logical_start, pr.len))
		{
			const bool	carry_unsettled = unsettled &&
				(it.record.link.src_dv_gen == 0 || (it.record.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
			SiftDerivedRecord kept = it.record;

			kept.link.flags = (it.record.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) |
				(carry_unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0) | SIFT_DERIVED_BATCH_DV;
			PUSH_SPLIT(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
		}
		else
		{
			int			prior_idx = -1;

			if (pr.payload_id != 0 && !(it.record.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				prior_idx = out->npriors;
				PUSH_SPLIT(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, it.record);
			}
			PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
					   ((SiftPreaggDirtyRange) {part_idx, pr.logical_start, end, prior_idx}));
		}
		covered = end;
	} while (sift_derived_range_iter_next(&it));
	if (covered < desc->ngranules)
		PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
				   ((SiftPreaggDirtyRange) {part_idx, covered, desc->ngranules, -1}));
}

void
sift_derived_split_add_part(const SiftDerivedPartPlan *pp, int part_idx,
							const SiftDerivedLedger *previous, SiftPreaggSplitOut *out)
{
	int			prior_idx = -1;

	if (pp->has_old && previous != NULL)
	{
		const SiftDerivedRecord *old = sift_derived_record(previous, pp->source.part.part_gen);

		if (old != NULL && old->link.derived_gen != 0)
		{
			prior_idx = out->npriors;
			PUSH_SPLIT(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, *old);
		}
	}
	PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
			   ((SiftPreaggDirtyRange) {part_idx, 0, pp->ngranules, prior_idx}));
}

void
sift_derived_split_bisect(SiftPreaggSplitOut *split, int target_ranges)
{
	while (split->ndirty < target_ranges)
	{
		int			best = -1;
		uint32		best_span = 1;

		for (int i = 0; i < split->ndirty; i++)
		{
			const uint32 span = split->dirty[i].end - split->dirty[i].first;

			if (span > best_span)
			{
				best_span = span;
				best = i;
			}
		}
		if (best < 0)
			break;
		{
			const SiftPreaggDirtyRange orig = split->dirty[best];
			const uint32 mid = orig.first + (orig.end - orig.first) / 2;

			split->dirty[best].end = mid;
			PUSH_SPLIT(split->dirty, split->ndirty, split->dirty_cap, SiftPreaggDirtyRange,
					   ((SiftPreaggDirtyRange) {orig.part_idx, mid, orig.end, orig.prior_idx}));
		}
	}
}

