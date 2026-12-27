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

#endif							/* SIFT_AGG_DISTINCT_TIERED_H */
