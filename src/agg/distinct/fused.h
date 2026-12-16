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

extern SiftFusedDistinct *sift_fused_create(MemoryContext cx, uint64 budget_bytes);
extern SiftFusedDistinct *sift_fused_create_ex(MemoryContext cx, uint64 budget_bytes, uint64 radix_cap);
extern void sift_fused_set_budget(SiftFusedDistinct *f, uint64 budget_bytes);
extern bool sift_fused_add(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask);
/* Returns n, or index of first entry that does not fit budget */
extern uint32 sift_fused_add_batch(SiftFusedDistinct *f, const uint32 *gids, const uint64 *vals, const uint64 *masks, uint32 n);
/* Visits every distinct (gid, val) once with its full OR'd seen_mask (deduplicates buckets first) */
extern void sift_fused_each(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg);
/* Incrementally drains buckets/table into fn, freeing each bucket immediately as it drains, then frees f */
extern void sift_fused_drain(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg);
extern uint64 sift_fused_bytes(const SiftFusedDistinct *f);
extern void sift_fused_free(SiftFusedDistinct *f);

#endif							/* SIFT_AGG_DISTINCT_FUSED_H */
