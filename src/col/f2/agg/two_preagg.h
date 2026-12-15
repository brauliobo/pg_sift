/*
 * col/f2/agg/two_preagg.h - Sift Two-Level Aggregate answering clean granules of a LATERAL unnest directly from per-fact element cubes (col/f2/preagg/v2.h), falling back to UnRun only for dirty/L0 granules.
 */
#ifndef SIFT_COL_F2_AGG_TWO_PREAGG_H
#define SIFT_COL_F2_AGG_TWO_PREAGG_H

#include "postgres.h"

#include "access/skey.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

struct SiftAggGroup;
struct SiftAggScanStats;
struct SiftAggSpec;
struct SiftScopeRouter;
struct SiftAggStarRun;
struct SiftTwoCellsPlan;
struct SiftTwoExtPlan;
struct TwoGranSet;

struct SiftTwoSharedArm;

extern bool sift_agg_unnest_two_level(const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group,
									  const struct SiftTwoCellsPlan *plan, const struct SiftAggSpec *inner_spec,
									  struct SiftAggGroup *inner_group, Relation heap, Relation index,
									  ScanKey keys, int nkeys, Snapshot snap,
									  const struct SiftScopeRouter *router, struct SiftAggScanStats *stats,
									  struct SiftAggStarRun *star, bool *used_fallback);
extern bool sift_agg_unnest_two_level_multi(struct SiftTwoSharedArm *arms, int narms,
											Relation heap, Relation index, ScanKey keys, int nkeys,
											Snapshot snap, const struct SiftScopeRouter *router);
extern bool two_preagg_lookup_distinct_ok(const struct SiftAggStarRun *star, const struct SiftTwoExtPlan *ext);
extern struct TwoGranSet *two_preagg_gran_set_new(MemoryContext cx);

#endif							/* SIFT_COL_F2_AGG_TWO_PREAGG_H */
