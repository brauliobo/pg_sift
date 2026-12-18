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

extern const AttrNumber *sift_agg_table_attnos(PlannerInfo *root, const RelOptInfo *leaf, const RelOptInfo *top);
extern bool sift_agg_compile_fact_source(struct AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern List *sift_agg_live_leaves(PlannerInfo *root, const RelOptInfo *parent);
extern AttrNumber sift_agg_leaf_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);
extern IndexOptInfo *sift_agg_index_as_parent(PlannerInfo *root, const RelOptInfo *leaf, Index top, const IndexOptInfo *ix);
extern bool sift_agg_partitioned_rel_ok(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_add_rows_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k);

/* The fact of a join the plan reads: a plain table that has a source, or a partitioned table */
extern bool sift_agg_join_fact_ok(PlannerInfo *root, RelOptInfo *fact);
/* The paths of the fact of a join: for each source of a plain table, the one plan over the partitions of a partitioned table */
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);

/* The paths for a partitioned table: one Sift Aggregate over the live partitions, whose indexes all lay the statement out alike */
extern double sift_agg_partition_rows_cost(const struct AggPlan *p, Cost *total);
extern void sift_agg_partition_cost(const struct AggPlan *p, double groups, Cost *startup, Cost *total);
/* the price of the scan of the index of the plan, bound once its pruning and route are fixed, which every arm of the candidate reads; NULL for a table or partitions */
extern const struct SiftAggAggPrice *sift_agg_plan_bound_scan(struct AggPlan *p);
/* the share of the granules a scan reads: those the key the parts are sorted by first keeps of a join of join_rows rows (spec.key_share), and those the scope route keeps */
extern double sift_agg_plan_read_share(const struct AggPlan *p, double join_rows);
/* the scan of the best K rows of a join of join_rows rows over the granules its keys and its scope route leave */
extern Cost sift_agg_plan_rows_scan_price(const struct AggPlan *p, double join_rows);
/* arm_note.c: EXPLAIN (SIFT) and sift.explain_why: what the path of the arm of cost scan over a join of join_rows rows was priced from (sift_agg_arm_cost_note) */
extern void sift_agg_arm_plan_note(const char *arm, const struct AggPlan *p, double scan, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

#endif							/* SIFT_AGG_PLAN_PART_H */
