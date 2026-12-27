/*
 * agg/plan/part.h - partitioned relation and multi-source fact planning helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_PART_H
#define SIFT_AGG_PLAN_PART_H

#include "postgres.h"

#include "nodes/pathnodes.h"

struct AggPlan;
struct SiftAggAggPrice;

/* What a planner does with a plan bound to one source of a fact: seeds the join of the statement in it and compiles the statement; for a partitioned fact it does so for a source of every partition */
typedef bool (*SiftAggCompileFn) (struct AggPlan *p, const void *stmt);
/* Adds the path of a plan that compiled: for a partitioned fact the one plan of all its partitions */
typedef void (*SiftAggAddFn) (struct AggPlan *p, const void *stmt);

extern bool sift_agg_compile_fact_source(struct AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);

/* The paths of the fact of a join: for each source of a plain table, the one plan over the partitions of a partitioned table */
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);

/* the price of the scan of the index of the plan, bound once its pruning and route are fixed, which every arm of the candidate reads; NULL for a table or partitions */
extern const struct SiftAggAggPrice *sift_agg_plan_bound_scan(struct AggPlan *p);
/* the share of the granules a scan reads: those the key the parts are sorted by first keeps of a join of join_rows rows (spec.key_share), and those the scope route keeps */
extern double sift_agg_plan_read_share(const struct AggPlan *p, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

#endif							/* SIFT_AGG_PLAN_PART_H */
