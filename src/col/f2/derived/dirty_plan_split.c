/*
 * col/f2/derived/dirty_plan_split.c - lineage and dirty-part splitting
 * helpers split from col/f2/derived/dirty_plan.c.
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
#include "col/f2/derived/dirty_plan_internal.h"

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
		? sift_derived_range_has_dirty(pp->dirty_bits, g, 1)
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

static bool
part_is_sliced(const SiftDerivedLedger *previous, uint64 part_gen)
{
	SiftDerivedRangeIter it;
	uint32		n = 0;

	if (previous == NULL)
		return false;
	sift_derived_range_iter_init(&it, previous, part_gen);
	while (sift_derived_range_iter_next(&it))
		if (++n > 1)
			return true;
	return false;
}

void
sift_derived_split_dirty_part(Relation base_rel, const SiftDerivedPartPlan *pp, int part_idx,
							  const SiftDerivedLedger *previous, SiftPreaggSplitOut *out)
{
	const SiftPartDesc *desc = &pp->source.part;
	const bool	has_dv = desc->dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(desc->flags & SIFT_PART_FLAG_DV_SETTLED);
	SiftDerivedRangeIter it;
	const SiftPart *part = NULL;
	const SiftGranuleDesc *dir = NULL;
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
	/* Once a source part has been split into multiple ledger slices, repack it in place on the next dirty refresh. */
	if (part_is_sliced(previous, desc->part_gen))
	{
		PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
				   ((SiftPreaggDirtyRange) {part_idx, 0, desc->ngranules, -1}));
		return;
	}
	do
	{
		const SiftDerivedPayloadRange pr = it.range;
		const uint32 end = sift_derived_range_end(pr);
		const bool	batched = pr.payload_id != 0 &&
			!(it.record.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
			end <= desc->ngranules;

		if (pr.logical_start > covered)
			PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
					   ((SiftPreaggDirtyRange) {part_idx, covered, pr.logical_start, -1}));
		if (batched && !sift_derived_range_has_dirty(pp->dirty_bits, pr.logical_start, pr.len))
		{
			const bool	carry_unsettled = unsettled &&
				(it.record.link.src_dv_gen == 0 || (it.record.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
			SiftDerivedRecord kept = it.record;

			kept.link.flags = (it.record.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) |
				(carry_unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0) | SIFT_DERIVED_BATCH_DV;
			PUSH_SPLIT(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
		}
		else if (batched && sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
				 (it.record.link.flags & SIFT_DERIVED_BATCH_DV) != 0 &&
				 desc->ngranules <= UINT16_MAX)
		{
			if (dir == NULL)
			{
				part = sift_part_open_desc(base_rel, desc, pp->source.part_id);
				if (part != NULL)
					dir = sift_part_granule_dir(base_rel, (SiftPart *) part);
			}
			if (dir != NULL)
			{
				const bool	carry_unsettled = unsettled &&
					(it.record.link.src_dv_gen == 0 || (it.record.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
				int			prior_idx = out->npriors;

				PUSH_SPLIT(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, it.record);
				for (uint32 g = pr.logical_start; g < end;)
				{
					uint32		run_end = g;

					if (!sift_derived_range_has_dirty(pp->dirty_bits, g, 1))
					{
						SiftDerivedRecord kept = it.record;
						uint64		rows = 0;

						while (run_end < end && !sift_derived_range_has_dirty(pp->dirty_bits, run_end, 1))
							rows += dir[run_end++].nrows;
						kept.part.nrows = rows;
						kept.link.flags = (it.record.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) |
							(carry_unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0) | SIFT_DERIVED_BATCH_DV;
						SIFT_INVARIANT(sift_derived_range_slice(&kept, g, run_end - g, false),
									   "sift_derived_split_dirty_part: range slice failed");
						PUSH_SPLIT(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
					}
					else
					{
						while (run_end < end && sift_derived_range_has_dirty(pp->dirty_bits, run_end, 1))
							run_end++;
						PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
								   ((SiftPreaggDirtyRange) {part_idx, g, run_end, prior_idx}));
					}
					g = run_end;
				}
			}
			else
			{
				const int	prior_idx = out->npriors;

				PUSH_SPLIT(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, it.record);
				PUSH_SPLIT(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange,
						   ((SiftPreaggDirtyRange) {part_idx, pr.logical_start, end, prior_idx}));
			}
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
sift_derived_split_bisect(SiftPreaggSplitOut *split, const SiftDerivedPartPlan *parts, int target_ranges)
{
	while (split->ndirty < target_ranges)
	{
		int			best = -1;
		uint32		best_dirty = 1;

		for (int i = 0; i < split->ndirty; i++)
		{
			const SiftPreaggDirtyRange r = split->dirty[i];
			const uint64 *bits = parts != NULL ? parts[r.part_idx].dirty_bits : NULL;
			const uint32 span = r.end - r.first;
			const uint32 dirty = bits != NULL ? sift_derived_range_count_dirty(bits, r.first, span) : span;

			if (dirty > best_dirty)
			{
				best_dirty = dirty;
				best = i;
			}
		}
		if (best < 0)
			break;
		{
			const SiftPreaggDirtyRange orig = split->dirty[best];
			const uint64 *bits = parts != NULL ? parts[orig.part_idx].dirty_bits : NULL;
			uint32		mid = orig.first + (orig.end - orig.first) / 2;

			if (bits != NULL)
			{
				const uint32 half = best_dirty / 2;
				uint32		seen = 0;

				for (uint32 g = orig.first; g < orig.end; g++)
				{
					if (sift_derived_range_has_dirty(bits, g, 1) && ++seen == half)
					{
						mid = g + 1;
						break;
					}
				}
			}
			split->dirty[best].end = mid;
			PUSH_SPLIT(split->dirty, split->ndirty, split->dirty_cap, SiftPreaggDirtyRange,
					   ((SiftPreaggDirtyRange) {orig.part_idx, mid, orig.end, orig.prior_idx}));
		}
	}
}

