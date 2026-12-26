/*
 * agg/distinct/fused_spill.h - partitioned incremental spill for fused COUNT(DISTINCT) arms:
 * stores (group_prefix, val, mask) once per distinct pair and merges masks with bitwise OR,
 * avoiding N-arm record expansion and double-table peaks.
 */
#ifndef SIFT_AGG_DISTINCT_FUSED_SPILL_H
#define SIFT_AGG_DISTINCT_FUSED_SPILL_H

#include "postgres.h"

#include "agg/budget.h"
#include "agg/distinct/distinct.h"

typedef struct SiftFusedSpill SiftFusedSpill;

#endif							/* SIFT_AGG_DISTINCT_FUSED_SPILL_H */
