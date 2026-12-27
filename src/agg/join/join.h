/*
 * agg/join/join.h - the joins of Sift Aggregate that are not an aggregate of one table: the partitioned (Grace) hash join of join.c and the ASOF join of join_asof.c. Each is a CustomScan the planner offers
 * for a join of the statement through the join path hook (the one of bm25/planner/planner.c hands every join to sift_agg_join_paths, sift_agg_asof_paths and sift_agg_semi_paths), only when a relation under the join has an
 * index of format major 2; PostgreSQL's own join stays among the paths, and the cheapest is the one planned. The node computes everything when it is first asked, into a tuplestore that spills past
 * work_mem, so that the parent reads the rows of the join as it reads any scan.
 */
#ifndef SIFT_AGG_JOIN_JOIN_H
#define SIFT_AGG_JOIN_JOIN_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

extern PGDLLIMPORT const CustomScanMethods sift_agg_join_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_asof_plan_methods;

extern void sift_agg_materialize_inner(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);
extern void sift_agg_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);
extern bool sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, List **restrictlist);

/* Has a base relation among relids an index of the format of Sift Aggregate? The joins are offered for those statements only */
extern bool sift_agg_rels_have_index(PlannerInfo *root, Relids relids);
/* Does a relation of the statement belong to the library (a sift_table, or a table with a sift or sift_col index): a statement that has none is no concern of its hooks */
extern bool sift_query_touches_sift(PlannerInfo *root);

#endif							/* SIFT_AGG_JOIN_JOIN_H */
