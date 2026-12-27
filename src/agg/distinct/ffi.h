#ifndef SIFT_AGG_DISTINCT_FFI_H
#define SIFT_AGG_DISTINCT_FFI_H

#include "postgres.h"
#include "agg/ffi.h"
#include "core/host.h"
#include "agg/vec.h"
#include "agg/planning.h"
#include "agg/engine.h"
#include "core/bounds.h"
#include "core/limits.h"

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

typedef struct SiftTieredSet SiftTieredSet;

typedef struct SiftDistinct SiftDistinct;

/* The key of a row of several columns */
typedef SiftBytes SiftDistinctKey;

/* Numeric wire bytes with display scale zeroed so 1.0 and 1.00 have identical bytes; caller pfree()s. */
extern bytea *sift_distinct_numeric_wire(Datum d);

#define SIFT_DIST_CACHE_BYTES	64

typedef struct SiftDistCache
{
	uint64		hash;
	uint32		tag;
	uint32		len1;
	uint8		bytes[SIFT_DIST_CACHE_BYTES];
} SiftDistCache;

#define SIFT_FUSED_MAX_ARMS		64

typedef struct SiftFusedDistinct SiftFusedDistinct;

typedef void (*SiftFusedVisitFn) (void *arg, uint32 gid, uint64 val, uint64 mask);

typedef struct SiftFusedIter
{
	uint32		bucket;
	size_t		idx;
	bool		drain;
} SiftFusedIter;

extern SiftFusedDistinct *sift_fused_create_ex(MemoryContext cx, uint64 budget_bytes, uint64 radix_cap);
extern void sift_fused_set_stats(SiftFusedDistinct *f, void *stats);
#define FUSED_RADIX_CAP (UINT64CONST(1) << 16)
static inline SiftFusedDistinct *
sift_fused_create(MemoryContext cx, uint64 budget_bytes)
{
	SiftFusedDistinct *f = sift_fused_create_ex(cx, budget_bytes, sift_limit(dist_fused_radix, FUSED_RADIX_CAP));

#ifdef SIFT_TESTING
	sift_fused_set_stats(f, &sift_du_stats);
#endif
	return f;
}
extern void sift_fused_set_budget(SiftFusedDistinct *f, uint64 budget_bytes);
/* Returns n, or index of first entry that does not fit budget */
extern uint32 sift_fused_add_batch(SiftFusedDistinct *f, const uint32 *gids, const uint64 *vals, const uint64 *masks, uint32 n);
extern void sift_fused_iter_init(SiftFusedDistinct *f, SiftFusedIter *it, bool drain);
extern void sift_fused_iter_init_ex(SiftFusedDistinct *f, SiftFusedIter *it, bool drain, uint64 final_scratch_limit);
extern bool sift_fused_iter_next(SiftFusedDistinct *f, SiftFusedIter *it, uint32 *gid, uint64 *val, uint64 *mask);
extern void sift_fused_free(SiftFusedDistinct *f);

/* Visits every distinct (gid, val) once with its full OR'd seen_mask (deduplicates buckets first) */
static inline void
sift_fused_each(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	SiftFusedIter it;
	uint32		gid;
	uint64		val;
	uint64		mask;

	sift_phase_visit(sift_resource_id(agg_distinct_reduce, fused_each_visits, count));
	sift_fused_iter_init_ex(f, &it, false, (uint64) sift_limit(dist_final_scratch, PG_UINT32_MAX));
	while (sift_fused_iter_next(f, &it, &gid, &val, &mask))
		fn(arg, gid, val, mask);
}

/* Incrementally drains buckets/table into fn, freeing each bucket immediately as it drains, then frees f */
static inline void
sift_fused_drain(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	SiftFusedIter it;
	uint32		gid;
	uint64		val;
	uint64		mask;

	sift_fused_iter_init(f, &it, true);
	while (sift_fused_iter_next(f, &it, &gid, &val, &mask))
		fn(arg, gid, val, mask);
	sift_fused_free(f);
}

#endif	/* SIFT_AGG_DISTINCT_FFI_H */
