/*
 * col/f2/vacuum/int.h - helpers shared between the foreground vacuum/maintenance runner (run.c, plan.c), the maintenance requests (request.c) and the worker steps (maint.c).
 */
#ifndef SIFT_COL_F2_VACUUM_INT_H
#define SIFT_COL_F2_VACUUM_INT_H

#include "postgres.h"

#include "access/transam.h"
#include "datatype/timestamp.h"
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

/* Shared single-switch PG host op message for Rust vacuum orchestrators */
typedef struct CW14VacOp
{
	uint64		u0;
	uint64		u1;
	uint64		u2;
	int64		i64_0;
	int32		i0;
	int32		i1;
	uint32		u32_0;
	bool		b0;
	bool		b1;
	bool		b2;
	uint8		u8_0;
	const void *cp0;
	void	   *p0;
} CW14VacOp;

/* What a compaction sweep and the relocation of the tail are decided on; the layouts of sift-ffi vac_run_ffi.rs */
typedef struct SiftVacSweepInputs
{
	bool		preagg, list_lookup, snapshot_blocked, autovac, par_worker, cleanup, in_parallel, local_buffers, hold;
	int			vacuum_workers, parallel_workers, maintenance_workers, nentries;
} SiftVacSweepInputs;

typedef struct SiftVacRelocInputs
{
	uint64		reusable, dead_before, total_l0;
	double		tuples_removed;
	uint32		high_water;
	bool		has_l0_count;
} SiftVacRelocInputs;

typedef struct CW14VacGroupIn
{
	uint64		output_bytes;
	int			n;
	bool		is_join;
	bool		keep_level;
	bool		runs_in_mode;
	bool		drains_l0;
	bool		is_l0_group;
	uint8		_pad[3];
} CW14VacGroupIn;

typedef struct CW14VacPartCtx
{
	uint64		budget;
	uint64		spent;
	uint64		output_budget;
	uint64		horizon_u64;
	uint32		l0_count;
	uint32		l0_max;
	int			mode;
	int			paced_tier;
	uint8		compact_flags;
	bool		all;
	bool		l0_only;
	bool		keep_dead;
	bool		paced;
	bool		is_autovac;
	uint8		_pad[2];
} CW14VacPartCtx;

typedef struct CW14MaintStepIn
{
	int			kind;
	int			tier;
	Oid			db;
	uint32		l0_threshold;
	uint64		part_id;
	TimestampTz enqueued_at;
	uint64		budget;
	uint64		started_bytes;
	SiftMaintCursor cursor;
	bool		is_index;
	bool		indisvalid;
	bool		keep_dead;
	bool		vacuum_truncate;
	bool		worker_paced;
	uint8		_pad[3];
} CW14MaintStepIn;

#endif							/* SIFT_COL_F2_VACUUM_INT_H */
