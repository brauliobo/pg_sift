/*
 * col/f2/agg/two_scope.h - O(1) Sift Scope Summary executor for two-level per-fact list aggregates (Sift Two-Level Aggregate).
 */
#ifndef SIFT_COL_F2_AGG_TWO_SCOPE_H
#define SIFT_COL_F2_AGG_TWO_SCOPE_H

#include "postgres.h"

#include "access/skey.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

struct SiftAggGroup;
struct SiftAggSpec;
struct SiftAggStarRun;
struct SiftTwoExtPlan;
struct TwoHash;

extern bool sift_agg_two_scope_eligible(const struct SiftAggSpec *inner_spec);
extern bool sift_agg_two_scope_level(const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group,
									 const struct SiftTwoExtPlan *ext, const struct SiftAggSpec *inner_spec,
									 PlanState *inner_ps, Relation heap, Relation index, ScanKey keys, int nkeys,
									 Snapshot snap, struct SiftAggStarRun *star, struct TwoHash *spine_hash,
									 TupleDesc arm_desc, bool *delta_mode_out);

#endif							/* SIFT_COL_F2_AGG_TWO_SCOPE_H */
