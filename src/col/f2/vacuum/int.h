/*
 * col/f2/vacuum/int.h - helpers shared between the foreground vacuum/maintenance runner (run.c, plan.c), the maintenance requests (request.c) and the worker steps (maint.c).
 */
#ifndef SIFT_COL_F2_VACUUM_INT_H
#define SIFT_COL_F2_VACUUM_INT_H

#include "postgres.h"

#include "access/transam.h"
#include "utils/rel.h"

#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/sched.h"

#define SIFT_COMPACT_FOLD_DELTA  (1U << 0)
#define SIFT_COMPACT_REWRITE_DEAD (1U << 1)
#define SIFT_COMPACT_SETTLE_L0   (1U << 2)

/* run.c: sealing, per-partition compaction, projection refresh and tail shrinking */
extern void sift_f2_vac_seal_parts(Relation rel, FullTransactionId horizon, const SiftPartitionEntry *target, uint64 *settled_version);
extern SiftMaintStep sift_f2_vac_compact_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e,
												  FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx,
												  uint64 budget, uint64 *written, const SiftMaintClaim *paced,
												  bool all, bool l0_only, bool keep_dead, uint8 compact, bool *progress);
extern SiftMaintStep sift_f2_vac_fold_high_cd(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
											SiftCompactCut cut, MemoryContext cx, uint64 *written, bool keep_dead, bool *progress);
/* plan.c: the compaction groups of a partition */
extern uint64 sift_f2_vac_plan_budget(uint64 budget);
extern SiftCompactGroup *sift_f2_vac_plan_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np,
													FullTransactionId horizon, SiftCompactCut cut, bool keep_dead, SiftCompactMode mode,
													uint8 compact, uint64 budget, int *ngroups, bool *settle_deltas, bool selected);
extern bool sift_f2_vac_mode_runs_group(SiftCompactMode mode, const SiftPartDesc *parts, int np, const SiftCompactGroup *group);
/* The groups the plan of the partition has now that the compaction of the mode runs; *l2_groups: those of a compact_l1 plan it leaves to compact_l2 */
extern int	sift_f2_vac_planned_groups(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
									   SiftCompactCut cut, bool keep_dead, SiftCompactMode mode, uint8 compact, bool *settle, int *l2_groups);
extern SiftTailShrinkResult sift_f2_vac_shrink_tail(Relation rel, FullTransactionId horizon, int64 hot_cut, SiftMaintCursor *cursor);

/* request.c: transaction-end request coalescing */
extern void sift_f2_vac_clear_asked_rel(Oid relid);
extern bool sift_f2_vac_request_parts(Relation rel, SiftMaintKind kind, int tier, uint32 urgency, uint64 part_id, const uint8 *key_lo, bool wake_backoff, uint64 horizon);
#ifdef SIFT_TESTING
/* The requests of the kind for the relation the transaction asked: +1 for each of a partition, -1 for each of the whole relation */
extern int	sift_f2_vac_asked(Oid relid, int kind);
#endif

/* maint.c: compaction tiering */
extern uint32 sift_f2_fold_pages(Relation rel, const SiftPartitionEntry *e);
extern bool sift_f2_vac_has_high_cd(Relation rel, const SiftPartitionEntry *e);
extern bool sift_f2_vac_request_compact(Relation rel, const SiftPartitionEntry *e, bool planned);

#endif							/* SIFT_COL_F2_VACUUM_INT_H */
