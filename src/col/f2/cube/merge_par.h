/*
 * col/f2/cube/merge_par.h - shared parallel key-range merge engine (merge_par.c).
 *
 * Leader plans skew-weighted key-range items into SHM (SiftScopeParMergePlan); all
 * participants dynamically steal items heaviest-first, streaming O(1)-L1 shards into
 * a SharedFileSet; after a barrier, the leader stitches raw shard bytes in ascending
 * key-ordinal order into SiftEmitStream, byte-for-byte identical to sift_scope_merge().
 */
#ifndef SIFT_COL_CUBE_MERGE_PAR_H
#define SIFT_COL_CUBE_MERGE_PAR_H

#include "port/atomics.h"
#include "storage/sharedfileset.h"
#include "storage/spin.h"

#include "col/f2/cube/meta.h"
#include "col/f2/scope/handoff.h"

#define SIFT_SCOPE_PAR_MERGE_MAX_ITEMS	256
#define SIFT_SCOPE_PAR_MERGE_MAX_SRC	64

typedef struct SiftScopeParMergeItem
{
	uint32		key_lo;
	uint32		key_hi;
	uint64		weight;
} SiftScopeParMergeItem;

typedef struct SiftScopeParMergePlan
{
	uint32		nitems;
	uint32		active_items;
	uint32		nsrc;
	uint32		nkeys;
	uint32		nrings;
	bool		wide;
	bool		report_ranges;
	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];
	uint32		slice_base[SIFT_SCOPE_PAR_MERGE_MAX_SRC];
	SiftScopeParMergeItem items[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS];
	uint32		order[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS];	/* descending weight */
	pg_atomic_uint32 next_order;
	SiftHandoffLen shard_len[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC];
	uint16		shard_slot[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC];	/* 0 = none, else slot + 1 */
	slock_t		pool_lock;
	uint32		pool_nslots;
	uint32		pool_next;
	uint32		pool_free_n;
	uint64		pool_slot_cap;
	uint32		pool_free[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC];
	uint32		em_ranges;
	int64		em_cuts[SIFT_SCOPE_PAR_MERGE_MAX_SRC];
} SiftScopeParMergePlan;

/* Leader: compute slice_base[] and build skew-weighted heaviest-first key-range items.
 * Returns false when neither keys nor member months have parallel work. */
extern bool sift_scope_par_merge_plan(const SiftScopeMergeJob *job, int np,
									  SiftScopeParMergePlan *plan);

/* Leader: bind a bounded shared-memory handoff pool of shm_cap bytes to plan.
 * Shards claim slots without blocking, recycle them on ordered stitch, and spill only excess. */
extern void sift_scope_par_merge_set_handoff(SiftScopeParMergePlan *plan, uint64 shm_cap);

/* All participants (leader + workers): atomically steal items in descending weight order,
 * stream-merge [key_lo, key_hi) using O(1) L1 memory, and write per-item shards into the
 * shared handoff pool (when shm != NULL) or SharedFileSet files named "<prefix>.<item_idx>". */
extern void sift_scope_par_merge_worker(const SiftScopeMergeJob *job,
										SiftScopeParMergePlan *plan,
										SharedFileSet *fs, const char *prefix,
										char *shm);

/* Leader (after barrier): stitch shards 0..plan->nitems-1 in ascending key-ordinal order
 * into final SiftScopeWrite output (including L0, DICT, ENT_ROUTE, ENTITY_MONTH, MEMKEYS),
 * recycling each shard's handoff slot as it is consumed. */
extern void sift_scope_par_merge_finish(const SiftScopeMergeJob *job,
										SiftScopeParMergePlan *plan,
										SharedFileSet *fs, const char *prefix,
										char *shm);

#ifdef SIFT_TESTING
struct SiftEmitStreamStitch;
extern void (*sift_scope_par_merge_stitch_hook) (uint32 shard_idx,
												 const struct SiftEmitStreamStitch *info);
#endif

#endif							/* SIFT_COL_CUBE_MERGE_PAR_H */
