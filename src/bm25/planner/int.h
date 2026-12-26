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

typedef struct ScanCand
{
	IndexOptInfo *index;
	List	   *queries;			/* operands of the sift quals */
	List	   *residual;			/* RestrictInfos the scan evaluates itself */
	int64		late_k;				/* > 0: the scan checks them on the rows it hands out, asked for this many hits (SIFT_PRIV_LATE) */
	int64		late_rows;			/* ... to take this many rows */
	List	   *attr;				/* SIFT_PRIV_ATTR: tests of INCLUDE columns among the residual quals, which stay there to be rechecked */
	List	   *attr_params;		/* SIFT_EXPR_ATTR_PARAMS: Param operands referenced by SIFT_PRIV_ATTR */
	double		attr_sel;			/* the fraction of the rows they keep */
	List	   *semi;				/* SIFT_PRIV_SEMI: tables of the join the scan reads the keys of, to test the INCLUDE column they are joined on */
	Relids		semi_rels;			/* ... and their rels: the rows the join keeps of the scan's are then the scan's own */
	bool		attr_all;			/* they are every residual qual: nothing is checked late */
	int			ngroup_cols;		/* grouped count: distinct int-like INCLUDE group keys (0: scalar count) */
	int			group_col[SIFT_ATTR_MAXCOLS];
	AttrNumber	group_attno[SIFT_ATTR_MAXCOLS];
	Oid			group_type[SIFT_ATTR_MAXCOLS];
	List	   *group_exprs;		/* raw GROUP BY expressions for estimate_num_groups */
} ScanCand;

typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;

/*
 * The query's leading sort keys that its rel can sort by, and the order a scan that sorts by them delivers:
 * the keys, then the score that breaks their ties when it is the next sort key. keyops are what the executor
 * sorts with (operator, collation, NULLS FIRST of each key); exprs read the rel's columns.
 */
typedef struct KeyedOrder
{
	List	   *pathkeys;
	List	   *exprs;
	List	   *keyops;
} KeyedOrder;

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

/* The estimates the paths of one index share: the matches and their cost, and what the filter bitmap keeps and where */
typedef struct ScanEst
{
	ScanCost	sc;
	SiftFilterEst fe;
} ScanEst;

/* bm25/planner/match.c */
extern bool score_walker(Node *node, ScoreRefs *refs);
extern bool reads_score_of(Node *node, Index relid);
extern bool is_partition(RelOptInfo *rel);
extern List *score_exprs(PlannerInfo *root, RelOptInfo *rel);
extern bool sorted_by_score(PlannerInfo *root, RelOptInfo *rel, PathKey **pk);
extern int64 scan_limit(PlannerInfo *root, bool ranked);

/* bm25/planner/ties.c: a scan whose rows go to an incremental sort under a LIMIT is told to hand out the group tied with the last */
extern void sift_tie_node(PlannedStmt *stmt, Plan *plan);

/* bm25/planner/plan.c: tlist with each score expression of the scan of rel that it lacks added as a junk column (a copy when one is added) */
extern List *score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist);

/* bm25/planner/path.c */
extern double sift_dict_cost(IndexOptInfo *index, List *queries);
extern bool sift_query_estimate(IndexOptInfo *index, List *queries, double *docs, double *postings, Cost *dict);
extern bool cheaper(CustomPath *a, CustomPath *b);

#endif							/* SIFT_PLANNER_INT_H */
