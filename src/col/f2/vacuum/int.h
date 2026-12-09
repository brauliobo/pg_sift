/*
 * col/f2/vacuum/int.h - helpers shared between the foreground vacuum/maintenance runner (run.c) and the maintenance queue and worker steps (maint.c).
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

/* run.c: sealing, per-partition compaction, projection refresh and tail shrinking */
extern void sift_f2_vac_seal_parts(Relation rel, FullTransactionId horizon, const SiftPartitionEntry *target);
extern SiftMaintStep sift_f2_vac_compact_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e,
												  FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx,
												  uint64 budget, uint64 *written, const SiftMaintClaim *paced,
												  bool all, bool l0_only, bool keep_dead, bool *progress);
extern SiftMaintStep sift_f2_vac_fold_high_cd(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
											SiftCompactCut cut, MemoryContext cx, uint64 *written, bool keep_dead, bool *progress);
extern SiftTailShrinkResult sift_f2_vac_shrink_tail(Relation rel, FullTransactionId horizon, int64 hot_cut);

/* maint.c: transaction-end request coalescing and compaction tiering */
extern void sift_f2_vac_clear_asked_rel(Oid relid);
extern bool sift_f2_vac_has_high_cd(Relation rel, const SiftPartitionEntry *e);
extern int	sift_f2_vac_compact_tier(const SiftPartitionEntry *e);
extern int	sift_f2_vac_compact_tier_rel(Relation rel, const SiftPartitionEntry *e);
extern bool sift_f2_vac_request_compact(Relation rel, const SiftPartitionEntry *e);

#endif							/* SIFT_COL_F2_VACUUM_INT_H */
