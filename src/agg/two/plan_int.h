/*
 * agg/two/plan_int.h - the state of the planning of one two-level aggregate, shared by agg/two/plan.c (the arms, the outer aggregate, the path) and agg/two/label.c (what EXPLAIN says).
 */
#ifndef SIFT_AGG_TWO_PLAN_INT_H
#define SIFT_AGG_TWO_PLAN_INT_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/refuse.h"
#include "agg/two/int.h"

typedef struct TwoArm
{
	RelOptInfo *rel;			/* the sub-select of the arm in the outer statement */
	PlannerInfo *sub;
	List	   *cols;			/* of each column of the outer FROM item, the expression of the arm's target list it is */
	List	   *id;				/* the group expression of the arm that is the unique row id */
	Path	   *path;			/* the subquery scan of the arm over its Sift Aggregate path, whose tuple is a cell */
} TwoArm;

/* One outer dimension relation (or combined preserved spine) joined to the arms */
typedef struct TwoDim
{
	RelOptInfo *rel;			/* base rel or JoinRel of this outer dimension */
	Relids		rels;			/* base relids contained in this dimension */
	Path	   *path;
	TwoDimKind	kind;
	List	   *cell_keys;		/* the expressions of the arms / earlier dims of the equalities */
	List	   *spine_keys;		/* ... and those of this dimension */
	List	   *ops;			/* the equality operator of each, its left operand the cell's */
	List	   *colls;
	List	   *null_safe;		/* IS NOT DISTINCT FROM: a NULL equals a NULL */
	List	   *match_quals;	/* the other conditions of this join: a cell and a dim row match when they hold */
} TwoDim;

typedef struct TwoPlan
{
	PlannerInfo *root;
	RelOptInfo *input;			/* the input of the outer aggregate: the FROM item, or its join to the outer dims */
	RelOptInfo *rel;			/* the FROM item of the arms */
	Index		srti;
	int			ndims;
	TwoDim	   *dim;
	List	   *post_quals;		/* the WHERE above LEFT JOINs: tested on each joined row */
	int			ncols;
	int			narms;
	int			arm_capacity;
	TwoArm	   *arm;
	SiftAggSpec *spec;			/* the outer aggregate: its columns are the inputs */
	List	   *inputs;			/* the expression of each input over the columns of the FROM item */
	List	   *dist_bases;		/* non-volatile base expressions of fusable COUNT(DISTINCT) calls */
	List	   *scan_tlist;		/* the keys, then the aggregates */
	List	   *group_exprs;
	bool		sorted;			/* the groups can leave in the order of the GROUP BY / ORDER BY */
	List	   *sort;			/* of each sort key: its column of the group tuple, sort operator, collation and nulls_first */
	List	   *sort_clauses;	/* SortGroupClause list matching sort (for pathkeys) */
	AggRefusal	why_code;		/* refusal code paired with why */
	char	   *why;			/* the first reason the statement is no two-level aggregate */
	bool		candidate;		/* an arm is a Sift Aggregate scan: a refusal of the arms is worth reporting (a statement whose arms the scan does not answer names none) */
} TwoPlan;

/* The labels of EXPLAIN (agg/two/int.h TwoLabel) of the planned aggregate, as String nodes */
extern List *sift_two_labels(const TwoPlan *t);
/* Align TwoPlan sort spec with ORDER BY when satisfiable from scan_tlist, else drop redundant GROUP BY sort */
extern void sift_two_plan_sort(TwoPlan *t);
/* > 0 key identifying conditional COUNT(DISTINCT) calls sharing the same non-volatile integer value expression */
extern int16 sift_two_dist_fuse_key(TwoPlan *t, const Aggref *a, Oid typid);

/* how an arm reads its cells: a plan PostgreSQL runs, a scope summary, stored preaggregates, or raw granules of its index */
typedef enum TwoArmRead
{
	TWO_ARM_PG,
	TWO_ARM_SCOPE,
	TWO_ARM_STORED,
	TWO_ARM_RAW,
} TwoArmRead;

typedef struct TwoSummaryMemo
{
	Oid			oid[32];
	double		share[32];
	Cost		read_cost[32];
	int			n;
} TwoSummaryMemo;

extern TwoArmRead sift_two_arm_read(const Path *arm_path, bool has_row_id, const CustomPath **group, SiftAggSpec **ispec);
extern bool sift_two_gen_fits(const TwoPlan *t, double cells, double groups);
extern bool sift_two_cohort_worth_stored(const TwoPlan *t, const List *stored_arms);

#endif							/* SIFT_AGG_TWO_PLAN_INT_H */
