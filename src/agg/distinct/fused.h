/*
 * agg/distinct/fused.h - SiftFusedDistinct: fuses up to 64 COUNT(DISTINCT col) FILTER (WHERE ...)
 * aggregates sharing the exact same distinct target column into a single hash table / radix-bucketed
 * set mapping (gid, val) -> uint64 seen_mask.
 */
#ifndef SIFT_AGG_DISTINCT_FUSED_H
#define SIFT_AGG_DISTINCT_FUSED_H

#include "postgres.h"

#include "agg/distinct/u64.h"
#include "agg/engine.h"
#include "core/bounds.h"
#include "core/limits.h"

#define SIFT_FUSED_MAX_ARMS		64

/* Whether aggregate a is eligible for tiered inline AggAcc and SiftFusedDistinct */
static inline bool
sift_agg_distinct_fusable(const SiftAggCall *a)
{
	const SiftAggClass cls = sift_agg_col_class(&a->arg);

	return a->kind == SAGG_COUNT_DISTINCT && a->nxcols == 0 &&
		(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
}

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

#endif							/* SIFT_AGG_DISTINCT_FUSED_H */
