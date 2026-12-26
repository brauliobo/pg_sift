/*
 * agg/distinct/tiered.h - 3-tier adaptive per-group COUNT(DISTINCT) inside the 32-byte AggAcc
 * before spilling to Tier 3 (SiftDu64G):
 *   Tier 0 (TIER_INLINE):    1..3 uint64 values directly inside AggAcc (0 B extra heap allocation).
 *   Tier 1 (TIER_SLAB):      4..32 uint64 values in a compact pooled slab (64/128/256 B blocks).
 *   Tier 2 (TIER_BITSET):    33+ values in a compact dense bitset (64..1024 B, up to 8192 bits).
 *   Tier 3 (TIER_SPILLABLE): values moved to SiftDu64G keyed by gid (and from there to SiftDistinct).
 */
#ifndef SIFT_AGG_DISTINCT_TIERED_H
#define SIFT_AGG_DISTINCT_TIERED_H

#include "postgres.h"

#include "agg/acc_type.h"
#include "agg/distinct/u64.h"

#define SIFT_TIER_EMPTY			0
#define SIFT_TIER_INLINE		1
#define SIFT_TIER_SPILLABLE		4

#define SIFT_TIER_TAG_MASK		UINT64CONST(0x7)
#define SIFT_TIER_NAN_BIT		UINT64CONST(0x8)
#define SIFT_TIER_CNT_SHIFT		4

#define SIFT_TIER2_MAX_BITS		8192U

typedef struct SiftTieredSet SiftTieredSet;

typedef void (*SiftTieredEmitFn) (void *arg, uint64 val);

extern uint64 sift_tiered_bytes(const SiftTieredSet *ts);
extern void sift_tiered_free(SiftTieredSet *ts);

/*
 * Slow-path insertion for Tier 1..3 (promotes Tier 0 -> Tier 1 -> Tier 2 -> Tier 3 as needed).
 * Lazily creates *ts_ptr on first Tier 1 allocation and *gflat_ptr on first Tier 3 promotion.
 * Returns false if dist_budget is exhausted (leaving acc intact so the caller can flush to disk).
 */
extern bool sift_tiered_add_slow(MemoryContext cx, uint64 budget, SiftTieredSet **ts_ptr, SiftDu64G **gflat_ptr,
								 AggAcc *acc, uint32 gid, uint64 val);

/*
 * Finalizes acc in place into standard AggAcc {n=0, v0=count, v1=0, aux=has_nan}.
 * For TIER_SPILLABLE, sets v0=0 so the subsequent sift_du64g_groups() adds the Tier 3 count.
 */
extern void sift_tiered_finalize(AggAcc *acc);

/*
 * Emits all distinct uint64 values held in Tier 0/1/2 of acc via fn(arg, val),
 * frees any slab/bitset block held by acc, and resets acc to {n=0, v0=0, v1=0, aux=has_nan}.
 * A drained acc (n=0) holds nothing: draining it again leaves it as it is, its NaN included.
 * Note: TIER_SPILLABLE groups have their values in *gflat_ptr (flushed separately).
 */
extern void sift_tiered_drain_acc(SiftTieredSet *ts, AggAcc *acc, SiftTieredEmitFn fn, void *arg);

#endif							/* SIFT_AGG_DISTINCT_TIERED_H */
