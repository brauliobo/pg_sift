/*
 * col/f2/scope/impact.h - shared read-only scope refresh impact planner for sift.health() and refresh.
 */
#ifndef SIFT_F2_SCOPE_IMPACT_H
#define SIFT_F2_SCOPE_IMPACT_H

#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/cube/meta.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/f2/manifest/manifest.h"

typedef struct SiftScopeImpactPlan
{
	bool		valid;
	bool		delta_only_exempt;
	bool		can_handoff;
	bool		metadata_only_handoff;
	bool		pairs_dirty;
	bool		pairs_lock_busy;
	uint32		dirty_parts;
	uint64		dirty_granules;
	uint64		dirty_rows;
	uint64		est_rewrite_bytes;
	uint32		changed_members;
	uint32		dirty_chunks;
	uint32		total_chunks;
} SiftScopeImpactPlan;

extern uint32 sift_f2s_sorted_members(int64 *v, uint32 n);
extern uint32 sift_f2s_mark_dirty_chunks(const ScopeChunkReader *ocr, const int64 *part_keys,
										 const SiftScopeDirty *edits, uint32 nkeys,
										 bool *chunk_dirty, uint64 *est_bytes_out);
extern bool sift_scope_am_plan_impact(Relation heap, Relation base, Relation index,
									  const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan,
									  SiftScopeImpactPlan *out);

#endif							/* SIFT_F2_SCOPE_IMPACT_H */
