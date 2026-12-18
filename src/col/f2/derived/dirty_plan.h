/*
 * col/f2/derived/dirty_plan.h - single snapshot-bound dirty-range execution plan
 * shared by health/status, serial refresh, parallel refresh, and continuation.
 */
#ifndef SIFT_F2_DERIVED_DIRTY_PLAN_H
#define SIFT_F2_DERIVED_DIRTY_PLAN_H

#include "postgres.h"

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/index_range.h"
#include "core/progress.h"

typedef struct SiftDerivedPartPlan
{
	SiftDerivedSourcePart source;
	bool		reuse;
	bool		unsettled_carry;
	bool		has_old;
	bool		covered;
	bool		has_lineage;
	bool		before_cursor;
	bool		after_target;
	bool		budget_deferred;
	uint32		ngranules;
	uint32		dirty_granules;
	uint32		lookup_dirty_granules;
	uint32		lookup_kinds;
	uint32		nwords;
	uint64	   *dirty_bits;
	uint64		candidate_rows;
	uint64		candidate_bytes;
	uint64		est_rewrite_bytes;
	uint16		rebuild_reasons;
	uint16		defer_reasons;
} SiftDerivedPartPlan;

typedef struct SiftDerivedDirtyPlan
{
	MemoryContext cx;
	SiftDerivedPartPlan *parts;
	int			nparts;
	uint64		total_rows;
	uint64		dirty_parts;
	uint64		candidate_granules;
	uint64		candidate_rows;
	uint64		candidate_bytes;
	uint64		est_rewrite_bytes;
	uint64		admit_bytes;
	uint64		lookup_dirty_parts;
	uint64		lookup_dirty_granules;
	uint32		lookup_kinds;
	uint16		rebuild_reasons;
	uint16		defer_reasons;
	bool		has_work_after;
	bool		plan_budget_deferred;
	uint64		last_planned_gen;
	SiftDerivedResumeCursor cursor;
	uint64		target_gen;
} SiftDerivedDirtyPlan;

/* The bytes a refresh window is charged for a dirty part: its changed granules read plus the summary bytes expected out */
static inline uint64
sift_derived_part_admit_bytes(const SiftDerivedPartPlan *pp)
{
	return pp->candidate_bytes + pp->est_rewrite_bytes;
}

typedef enum SiftDerivedPartDisp
{
	SIFT_DPART_CLEAN_CARRY = 0,
	SIFT_DPART_UNSETTLED_CARRY,
	SIFT_DPART_DEFERRED_CARRY,
	SIFT_DPART_DEFERRED_PENDING,
	SIFT_DPART_LINEAGE,
	SIFT_DPART_REBUILD
} SiftDerivedPartDisp;

static inline SiftDerivedPartDisp
sift_derived_part_disp(const SiftDerivedPartPlan *pp, bool budget_defer, uint16 *defer_reasons)
{
	if (pp->reuse)
		return SIFT_DPART_CLEAN_CARRY;
	if (pp->unsettled_carry)
	{
		if (defer_reasons != NULL)
			*defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
		return SIFT_DPART_UNSETTLED_CARRY;
	}
	if (pp->before_cursor || pp->after_target)
	{
		if (defer_reasons != NULL)
			*defer_reasons |= SIFT_DDEFER_CURSOR;
		return (pp->has_old && pp->covered) ? SIFT_DPART_DEFERRED_CARRY : SIFT_DPART_DEFERRED_PENDING;
	}
	if (pp->budget_deferred || budget_defer)
	{
		if (defer_reasons != NULL)
			*defer_reasons |= SIFT_DDEFER_BUDGET;
		return (pp->has_old && pp->covered) ? SIFT_DPART_DEFERRED_CARRY : SIFT_DPART_DEFERRED_PENDING;
	}
	return pp->has_lineage ? SIFT_DPART_LINEAGE : SIFT_DPART_REBUILD;
}

extern void sift_derived_apply_carried_disp(SiftDerivedPartDisp disp, const SiftDerivedOps *ops,
											const SiftDerivedLedger *previous, const SiftDerivedSourcePart *s,
											const SiftDerivedRecord *old, bool by_granule, int *pos,
											SiftDerivedBuild *build, struct SiftSpool **pending);

extern void sift_derived_dirty_plan_build(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftDerivedOps *ops, const void *spec,
										  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
										  struct SiftDerivedListBuildView *lookup_view,
										  struct SiftJournalVerdict *verdict,
										  const SiftDerivedSourcePart *sources, int nsources,
										  bool allow_reuse, bool for_health, bool note_stats,
										  SiftDerivedResumeCursor cursor, uint64 scan_cap,
										  SiftDerivedDirtyPlan *out);
struct SiftBlockSort;
extern void sift_derived_plan_from_sorted(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftDerivedOps *ops, const void *spec,
										  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
										  struct SiftDerivedListBuildView *lookup_view,
										  struct SiftJournalVerdict *verdict,
										  struct SiftBlockSort *sorted, SiftDerivedResumeCursor cursor,
										  uint64 scan_cap, SiftDerivedDirtyPlan *out);
extern void sift_derived_report_telemetry(const SiftDerivedDirtyPlan *dplan, const SiftDerivedBuild *build,
										  uint16 defer_reasons);
extern void sift_derived_dirty_plan_free(SiftDerivedDirtyPlan *plan);
extern void sift_derived_split_dirty_part(const SiftDerivedPartPlan *pp, int part_idx,
										  const SiftDerivedLedger *previous, SiftPreaggSplitOut *out);
extern void sift_derived_split_add_part(const SiftDerivedPartPlan *pp, int part_idx,
										const SiftDerivedLedger *previous, SiftPreaggSplitOut *out);
extern void sift_derived_split_bisect(SiftPreaggSplitOut *split, int target_ranges);
extern bool sift_derived_records_unsettled_carry_ok(const SiftDerivedLedger *previous, uint64 src_gen, bool by_granule);
extern void sift_derived_carry_unsettled_part(const SiftDerivedLedger *previous,
											  const SiftDerivedSourcePart *s,
											  bool by_granule, SiftDerivedBuild *build);
extern void sift_derived_note_prev_tail(const SiftDerivedLedger *previous, int pos,
										uint64 last_prev_gen, SiftDerivedBuild *build);

#endif							/* SIFT_F2_DERIVED_DIRTY_PLAN_H */
