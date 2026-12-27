/*
 * bm25/planner/int.h - shared between the planner files (planner.c, planner_match.c, planner_path.c, planner_plan.c).
 */
#ifndef SIFT_PLANNER_INT_H
#define SIFT_PLANNER_INT_H

#include "bm25/eval/eval.h"
#include "bm25/planner/planner.h"
#include "bm25/ffi.h"

typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;

/* bm25/planner/match.c */
extern bool score_walker(Node *node, ScoreRefs *refs);
extern bool reads_score_of(Node *node, Index relid);
extern bool is_partition(RelOptInfo *rel);
extern List *score_exprs(PlannerInfo *root, RelOptInfo *rel);
extern bool sorted_by_score(PlannerInfo *root, RelOptInfo *rel, PathKey **pk);
extern int64 scan_limit(PlannerInfo *root, bool ranked);

/* bm25/planner/plan.c: tlist with each score expression of the scan of rel that it lacks added as a junk column (a copy when one is added) */
extern List *score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist);

/* bm25/planner/path.c */
extern double sift_dict_cost(IndexOptInfo *index, List *queries);
extern bool sift_query_estimate(IndexOptInfo *index, List *queries, double *docs, double *postings, Cost *dict);

#endif							/* SIFT_PLANNER_INT_H */
