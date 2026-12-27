/*
 * agg/distinct/u64.h - the exact set of the 64-bit values of an ungrouped COUNT(DISTINCT integer column): one open-addressing table of 8 byte values (0 is an empty entry, and the value 0 a flag),
 * where the generic set of agg/distinct/distinct.h pays a record, a hash and a partition for each value. The set is held
 * to a budget: sift_du64_add stops at the value whose growth would pass it, and the caller moves the values to the generic set (sift_du64_each), which spills.
 */
#ifndef SIFT_AGG_DISTINCT_U64_H
#define SIFT_AGG_DISTINCT_U64_H

#include "postgres.h"

static inline uint64
sift_du64_mix(uint64 x)
{
	x ^= x >> 32;
	x *= UINT64CONST(0xd6e8feb86659fd93);
	x ^= x >> 32;
	x *= UINT64CONST(0xd6e8feb86659fd93);
	return x ^ (x >> 32);
}

static inline uint64
sift_du64_pair_hash(uint64 v, uint32 gid)
{
	return sift_du64_mix(v ^ ((uint64) gid + 1) * UINT64CONST(0x9e3779b97f4a7c15));
}

typedef struct SiftDistinctU64 SiftDistinctU64;

/*
 * The grouped set: pairs (group, value) of a GROUP BY with COUNT(DISTINCT integer column). A group is the dense number its caller already has (the ext_idx of its slot in the group table), so a pair
 * is one entry of 16 bytes (the value and the group) in one open-addressing table and the count of its group goes up when a pair is new: no second table finds the group. The set says no, and adds
 * nothing, when what it would need passes the budget: the caller moves the pairs to the generic set (sift_du64g_pairs) and goes on there.
 *
 * A set whose table outgrows the cache keeps its pairs in 64 buckets by the top bits of their hash instead: a pair is appended to its bucket, and a bucket is deduplicated in a table that fits
 * the cache (the work is linear in the pairs, and no pair is a miss), so that the pairs of a scan of millions of rows cost a store, not a probe of a table of tens of megabytes.
 */
typedef struct SiftDu64G SiftDu64G;

#ifdef SIFT_TESTING
typedef struct SiftDuStats
{
	uint64		fused;
	uint64		converted;
	uint64		finished;
	uint64		accepted;
	uint64		buckets;
	uint64		largest;
	uint64		retained;
	uint64		allocated;
	uint64		used;
	uint64		peak;
	uint64		visits;
	uint64		probes;
	uint64		comparisons;
	uint64		sort_bound;
	uint64		sorted;
	uint64		emitted;
} SiftDuStats;

extern SiftDuStats sift_du_stats;
#endif

#endif							/* SIFT_AGG_DISTINCT_U64_H */
