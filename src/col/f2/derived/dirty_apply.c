/*
 * col/f2/derived/dirty_apply.c - carried-part disposition application for dirty-range plans (col/f2/derived/dirty_plan.h).
 */
#include "postgres.h"

#include "col/f2/derived/dirty_plan.h"
#include "col/f2/preagg/stats_test.h"
#include "core/spool.h"

static void
sift_derived_carry_unsettled_part(const SiftDerivedLedger *previous, const SiftDerivedSourcePart *s,
								  bool by_granule, SiftDerivedBuild *build)
{
	int			pos = sift_derived_lower(previous, s->part.part_gen);
	SiftDerivedRecord kept;

	while (sift_derived_next_record(previous, s->part.part_gen, &pos, &kept))
	{
		kept.link.src_dv_gen = s->part.dv_gen;
		kept.link.src_ndead = 0;
		kept.link.flags = SIFT_DERIVED_UNSETTLED_DV | (kept.link.flags & ~SIFT_DERIVED_GLOBAL_MEMBER);
		sift_derived_append_carried(build, &kept);
		if (!by_granule)
			break;
	}
	sift_derived_progress_carried(build, s->part.nrows);
	SIFT_PREAGG_STAT_ADD(summary_granules_reused, s->part.ngranules);
}

void
sift_derived_apply_carried_disp(SiftDerivedPartDisp disp, const SiftDerivedOps *ops,
								const SiftDerivedLedger *previous, const SiftDerivedSourcePart *s,
								const SiftDerivedRecord *old, bool by_granule, int *pos,
								SiftDerivedBuild *build, SiftSpool **pending)
{
	if (disp == SIFT_DPART_UNSETTLED_CARRY)
	{
		if (old != NULL && (old->link.flags & SIFT_DERIVED_GLOBAL_MEMBER))
			build->global_member_invalidated = true;
		sift_derived_carry_unsettled_part(previous, s, by_granule, build);
		build->reused_batches++;
		return;
	}
	if (disp == SIFT_DPART_CLEAN_CARRY || disp == SIFT_DPART_DEFERRED_CARRY)
	{
		int			local_pos = pos != NULL ? *pos : sift_derived_lower(previous, s->part.part_gen);

		if (disp == SIFT_DPART_CLEAN_CARRY)
		{
			build->reused_batches++;
			SIFT_PREAGG_STAT_ADD(summary_granules_reused, ops->kind == SIFT_AM_PREAGG ? s->part.ngranules : 0);
		}
		sift_derived_carry_records(previous, s, pos != NULL ? pos : &local_pos, build);
		return;
	}
	if (disp == SIFT_DPART_DEFERRED_PENDING && ops->merge_part != NULL && previous != NULL && previous->n > 0)
	{
		if (*pending == NULL)
			*pending = sift_spool_budget(build->budget / 16);
		sift_spool_write(*pending, s, sizeof(*s));
	}
}

