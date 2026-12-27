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
typedef SiftBytes SiftDistinctKey;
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
extern uint32 sift_fused_add_batch(SiftFusedDistinct *f, const uint32 *gids, const uint64 *vals, const uint64 *masks, uint32 n);
extern void sift_fused_iter_init(SiftFusedDistinct *f, SiftFusedIter *it, bool drain);
extern void sift_fused_iter_init_ex(SiftFusedDistinct *f, SiftFusedIter *it, bool drain, uint64 final_scratch_limit);
extern bool sift_fused_iter_next(SiftFusedDistinct *f, SiftFusedIter *it, uint32 *gid, uint64 *val, uint64 *mask);
extern void sift_fused_free(SiftFusedDistinct *f);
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
#endif	/* SIFT_AGG_DISTINCT_FFI_H */
