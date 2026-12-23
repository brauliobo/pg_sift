/*
 * col/f2/vacuum/run.h - the maintenance of VACUUM, autovacuum and sift.col_maintain() of a sift_col index, and the steps of its requests in the maintenance queue (f2_vacuum_run.c).
 */
#ifndef SIFT_COL_F2_VACUUM_RUN_H
#define SIFT_COL_F2_VACUUM_RUN_H

#include "postgres.h"

#include "access/genam.h"
#include "access/transam.h"
#include "storage/block.h"

#include "col/f2/compact/compact.h"
#include "core/maint/sched.h"
#include "core/f2/col_delta_anchor.h"

struct SiftManifestRead;
struct SiftPartDesc;
struct SiftPartSpec;
struct SiftPartitionEntry;
struct SiftXidHorizonCache;

typedef struct SiftVacSealable
{
	uint64		part_gen;
	BlockNumber header_blk;
} SiftVacSealable;

extern void sift_f2_vac_settle_or_seal_parts(Relation rel, const struct SiftPartitionEntry *cand,
											 bool all, const uint64 *gens, int ngens, bool settle_dv,
											 FullTransactionId dv_horizon, struct SiftXidHorizonCache *seal_hc,
											 const SiftVacSealable *prechecked, int nprechecked);

extern bool sift_f2_fold_due(Relation rel, SiftColDeltaAnchor anchor, uint64 bytes);
extern uint64 sift_f2_vac_output_budget(void);

extern bool sift_f2_vac_can_rewrite(uint64 output, int nparts);

extern bool sift_f2_vac_compact_group(Relation rel, const struct SiftPartSpec *spec,
									  const struct SiftPartitionEntry *e,
									  const uint64 *gens, int ngens, SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped,
									  FullTransactionId horizon, struct SiftCompactCut cut,
									  MemoryContext cx, struct SiftCompactResult *res, bool *progress);

/*
 * What a run does. CLEANUP, the cleanup of a vacuum: the stage is written, the matured extents are given back, the slabs that are due become parts and the settled parts are sealed; the rewriting is
 * requested of the maintenance workers, or done within sift.vacuum_rewrite_limit when the queue is not there. FULL (sift.col_maintain()) does all of it, now. MERGE_ALL (sift.merge with force) is
 * FULL that compacts every part of a partition (sift_compact_plan_all_cut), not the ones its policy picks.
 */
typedef enum SiftF2VacuumMode
{
	SIFT_F2_VACUUM_CLEANUP,
	SIFT_F2_VACUUM_MAINTAIN,
	SIFT_F2_VACUUM_FULL,
	SIFT_F2_VACUUM_MERGE_ALL
} SiftF2VacuumMode;

extern IndexBulkDeleteResult *sift_f2_vacuum_run(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode);
extern IndexBulkDeleteResult *sift_f2_vacuum_run_step(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode, SiftMaintStep *step_out);

/* One request of the queue for a sift_col index or a sift_table of format major 2, run by the step of core/maint/step.c */
extern SiftMaintStep sift_f2_maint_step(Relation rel, const SiftMaintClaim *claim);

/* Asks the queue for the kind of work (part_id 0: the whole relation); false when there is no queue (the caller does the work), as for a temporary relation, which no other process can open */
extern bool sift_f2_maint_request(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo);
extern void sift_f2_maint_request_settle(Relation rel, uint64 part_id, const uint8 *key_lo);
/* The same at a tier other than the one of the kind (core/maint/sched.h) */
extern SiftCompactPolicy sift_f2_compact_policy(Relation rel);
extern void sift_f2_queue_refresh(Relation index, Oid base, SiftRefreshPolicy policy);
extern void sift_f2_queue_refresh_wake(Relation index, Oid base, SiftRefreshPolicy policy);
extern bool sift_f2_maint_request_tier(Relation rel, SiftMaintKind kind, int tier, uint64 part_id, const uint8 *key_lo);
extern bool sift_f2_maint_wake(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo);

/*
 * A write or a read that finds a partition with SIFT_COMPACT_L0_FANOUT level-0 parts or more asks for their compaction: nothing waits for a VACUUM, which an append-only table never gets.
 * wanted (NULL: every partition) says which of the entries the caller touched
 */
extern void sift_f2_maint_note_parts(Relation rel, const struct SiftPartitionEntry *entries, int n, bool after_fold);
/* A flush added a part of level 0 to each of the partitions entries: their compaction asked for, woken past SIFT_COMPACT_L0_FANOUT, with one ranked partition selected under crowding */
extern void sift_f2_maint_note_flushes(Relation rel, const struct SiftPartitionEntry *entries, int n);
/* Whether the directory of rel is crowded with parts of level 0 (sift_compact_l0_crowded) */
extern bool sift_f2_l0_crowded(Relation rel);
extern bool sift_f2_request_tail_if_due(Relation rel);
extern bool sift_f2_maint_queue_rewrites(Relation rel, const struct SiftManifestRead *mr, bool backpressure);
extern void sift_f2_rescan_rel(Relation rel);

#endif							/* SIFT_COL_F2_VACUUM_RUN_H */
