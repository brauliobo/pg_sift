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
extern bool sift_agg_join_search_quals_raise(PlannerInfo *root);
extern bool sift_agg_path_raises_lookup(PlannerInfo *root, const Path *path, bool *raises);
extern void sift_agg_path_raises_store(PlannerInfo *root, const Path *path, bool raises);
extern void sift_agg_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);
extern bool sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, List **restrictlist);
extern void sift_agg_asof_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);
/* The distinct right side of a semi join that PostgreSQL joins as an inner join (JOIN_UNIQUE_INNER, JOIN_UNIQUE_OUTER) as a group-by of the scan (join/semi.c) */
extern void sift_agg_semi_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);

/* Has a base relation among relids an index of the format of Sift Aggregate? The joins are offered for those statements only */
extern bool sift_agg_rels_have_index(PlannerInfo *root, Relids relids);
/* Does a relation of the statement belong to the library (a sift_table, or a table with a sift or sift_col index): a statement that has none is no concern of its hooks */
extern bool sift_query_touches_sift(PlannerInfo *root);

/* The resno of the entry of a plan's target list that is the Var v (varno and varattno), 0 when none is: the column of the child that gives it */
extern int	sift_agg_child_resno(const List *tlist, const Var *v);
/* whether a Var is one of the columns a path outputs (its pathtarget holds expressions, not target entries) */
extern bool sift_agg_target_has(const PathTarget *target, const Var *v);
/* whether any RTE in relids contains a volatile function (subquery, VALUES, or function RTE) */
extern bool sift_agg_relids_have_volatile_rte(PlannerInfo *root, Relids relids);
/* whether any base rel in relids has volatile baserestrictinfo */
extern bool sift_agg_relids_have_volatile_quals(PlannerInfo *root, Relids relids);
/* whether all Vars in expr are resolvable from outer/inner pathtargets without subplans/volatile funcs */
extern bool sift_agg_join_expr_in_targets(Node *n, const PathTarget *ot, const PathTarget *it, bool allow_inner);

/* The paths of a base relation under an index of format major 2 (agg/cost/cost.c): its rows from the statistics of the index when they are trusted, then the scan with the filter of its join */
extern void sift_agg_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte);

#endif							/* SIFT_AGG_JOIN_JOIN_H */
