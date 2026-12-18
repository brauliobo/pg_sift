/*
 * agg/star/lazy.h - on-demand B-tree point probing with per-query memoization
 * for selective LEFT JOIN LATERAL and DISTINCT ON lookup dimensions.
 */
#ifndef SIFT_AGG_STAR_LAZY_H
#define SIFT_AGG_STAR_LAZY_H

#include "postgres.h"

#include "agg/ext.h"

struct PlanState;
struct SiftAggScanSrc;
struct SiftStarDim;
struct SiftStarProbe;

typedef struct SiftStarLazy SiftStarLazy;

extern bool sift_star_lazy_try(struct PlanState *ps, const SiftAggExt *x, int d,
							   uint64 budget, double unfiltered_fact_rows,
							   const struct SiftAggScanSrc *fact, MemoryContext cx, struct SiftStarDim *dim);
extern uint32 sift_star_lazy_probe(struct SiftStarDim *d, const struct SiftStarProbe *p, uint32 *match);
extern void sift_star_lazy_close(SiftStarLazy *lz);
extern bool sift_star_lazy_shared_hit(const SiftStarLazy *lz);
extern bool sift_star_lazy_same(const SiftStarLazy *a, const SiftStarLazy *b);
extern bool sift_star_lazy_same_pay(const SiftStarLazy *a, int pa, const SiftStarLazy *b, int pb);

#endif							/* SIFT_AGG_STAR_LAZY_H */
