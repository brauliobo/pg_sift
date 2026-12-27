/*
 * bm25/planner/int.h - shared between the planner files (planner.c, planner_match.c, planner_path.c, planner_plan.c).
 */
#ifndef SIFT_PLANNER_INT_H
#define SIFT_PLANNER_INT_H

#include "bm25/eval/eval.h"
#include "bm25/planner/planner.h"
#include "bm25/pushdown.h"

/* What reading a query's postings costs; est.docs and est.ndocs are the index's view of the matches */
typedef struct IndexWork
{
	Cost		cost;
	Cost		dict_cost;			/* the part of cost that every parallel participant pays: the dictionary lookups */
	double		pages;
	SiftEstimate est;
	bool		known;
} IndexWork;

typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;

/* Matching documents, the index work, and what verifying a candidate costs per heap tuple */
typedef struct ScanCost
{
	IndexWork	idx;
	double		docs;			/* tuples the scan fetches from the heap */
	Cost		qual;			/* residual quals per tuple */
	Cost		tuple;			/* heap access and residual quals per fetched tuple */
	Cost		page;			/* per page of a fetch in heap order */
	double		pass;			/* fraction of the fetched tuples that pass the scan's own quals */
} ScanCost;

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
extern bool cheaper(CustomPath *a, CustomPath *b);

#endif							/* SIFT_PLANNER_INT_H */
