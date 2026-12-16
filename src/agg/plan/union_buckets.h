/*
 * agg/plan/union_buckets.h - pre-recursive-leaf-planning rewrite for UNION ALL
 * of scalar aggregates with identical measures over different equality constants
 * on one scannable relation.
 */
#ifndef SIFT_AGG_PLAN_UNION_BUCKETS_H
#define SIFT_AGG_PLAN_UNION_BUCKETS_H

#include "nodes/parsenodes.h"

extern bool sift_agg_union_buckets_rewrite(Query *q, int *max_arms);

#endif
