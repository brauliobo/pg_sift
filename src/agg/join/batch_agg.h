/*
 * agg/join/batch_agg.h - Composable vectorized Sift Batch Aggregate over arbitrary SiftBatch
 * children (SiftHashJoin, SiftAgg, SiftWindow, SiftTopN, Append/SiftUnion, SubqueryScan, CteScan).
 *
 * Breaks out of terminal-only single-table UPPERREL_GROUP_AGG by pulling 2048-row SiftPipeBatch
 * chunks through SiftBatchPuller, folding into SiftAggGroup, and registering itself as a
 * SiftBatchProducer so nested derived tables, CTEs, and joins over aggregates stay vectorized.
 */
#ifndef SIFT_AGG_JOIN_BATCH_AGG_H
#define SIFT_AGG_JOIN_BATCH_AGG_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

extern PGDLLIMPORT const CustomPathMethods sift_agg_batch_agg_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_batch_agg_plan_methods;

/* Offer composable vectorized Sift Batch Aggregate path over join, subquery, CTE, or UNION ALL */
extern void sift_agg_batch_agg_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel,
									 GroupPathExtraData *extra);

extern double sift_agg_batch_path_rows(const Path *path);

/* Does path p contain an actual vectorized Sift operator (CustomPath or CTE with Sift CustomScan)? */
extern bool sift_agg_path_has_sift_op(PlannerInfo *root, const Path *p);

/* Does path p (or any child of an Append / SubqueryScan / Join / CustomPath) involve a Sift node or relation? */
extern bool sift_agg_path_has_sift(PlannerInfo *root, const Path *p);

#endif							/* SIFT_AGG_JOIN_BATCH_AGG_H */
