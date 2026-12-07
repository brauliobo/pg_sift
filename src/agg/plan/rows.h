/*
 * agg/plan/rows.h - row Top-N (ORDER BY ... LIMIT K) planning helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_ROWS_H
#define SIFT_AGG_PLAN_ROWS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"

struct AggPlan;

struct SiftAggRelSource;

/* plan_topn_rows.c: the path of ORDER BY columns LIMIT K of the rows of one table, at the UPPERREL_ORDERED stage */
extern void sift_agg_add_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
/* the rows of the one table of the statement, all of them in the order of its ORDER BY, from the columns of its store: the input of a node above that reads every row (Sift Distinct On); NULL when the store cannot give them */
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
/* the row Top-N of the one index in hand (a partition's), and its path once the scan is priced */
extern bool sift_agg_rows_compile(struct AggPlan *p, uint32 k);
extern Node *sift_agg_rows_window_aggs(Node *expr);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);
extern void sift_agg_rows_add(struct AggPlan *p, uint32 k, double offered, double fed, Cost scan, List *dims, Cost dims_startup, Cost dims_total);

/* plan_rows_out.c: the columns a row Top-N gives, and the dimensions of its join for EXPLAIN */
extern bool sift_agg_rows_outputs(struct AggPlan *p);
/* A sort key of a row Top-N: a column or an expression of the scan under any collation, since the heap of the best rows compares by the sort operator */
extern bool sift_agg_compile_sort_key(struct AggPlan *p, Expr *e, SiftAggCol *k);

#endif							/* SIFT_AGG_PLAN_ROWS_H */
