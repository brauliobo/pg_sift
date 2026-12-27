/*
 * agg/plan/rows.h - row Top-N (ORDER BY ... LIMIT K) planning helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_ROWS_H
#define SIFT_AGG_PLAN_ROWS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"

struct SiftAggRelSource;

/* the rows of the one table of the statement, all of them in the order of its ORDER BY, from the columns of its store: the input of a node above that reads every row (Sift Distinct On); NULL when the store cannot give them */
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);

#endif							/* SIFT_AGG_PLAN_ROWS_H */
