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

/* Eligible primary aggregate inputs of the outer aggregate (agg/two/spine.c) */
extern List *sift_two_candidates(PlannerInfo *root, RelOptInfo *input);
/* The FROM item of the arms and the outer dimensions for one candidate primary input (agg/two/spine.c) */
extern bool sift_two_from(TwoPlan *t, RelOptInfo *cand);
/* The shortest unique row id in sub's GROUP BY, or NIL (agg/two/disjoint.c) */
extern List *sift_two_row_id(PlannerInfo *sub);
/* Arms provably outer-group-disjoint from all other arms; fills *arm_id_attnos (agg/two/disjoint.c) */
extern Bitmapset *sift_two_disjoint_arms(const TwoPlan *t, List **arm_id_attnos);
/* the Vars of e are columns of the FROM item (0), of dim k (k + 1), or -1 if mixed / unknown */
extern int	sift_two_side(const TwoPlan *t, Node *e);
/* Rewrite plan references to outer dim Vars into OUTER_VAR / INNER_VAR slots and pack dims private list (agg/two/spine.c) */
extern List *sift_two_pack_dims(List *dims_raw, int narms, List *custom_plans, List **inputs);
/* Whether the outer aggregate's inputs, output, HAVING, join to the dims and the operators it calls may run in a parallel worker */
extern bool sift_two_outer_parallel_safe(const TwoPlan *t, RelOptInfo *output_rel, List *having);

/*
 * n with each placeholder the node computes as its expression: one that no outer join nulls (the grouping sets and pulled-up sub-selects mark them), or a strict expression of the
 * arms' columns, which is NULL on a row of the spine no cell matched as the placeholder is
 */
extern Node *sift_two_phvs(Node *n, TwoPlan *t);
/* n has a placeholder (an expression walker) */
extern bool sift_two_has_phv(Node *n, void *context);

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
extern Cost sift_two_arm_cost(const Path *arm_path, TwoArmRead read, const CustomPath *cp, const SiftAggSpec *ispec,
							  double *fold_cells, TwoSummaryMemo *memo, Oid *summary_oid_out, Cost *summary_read_out);
extern bool sift_two_arms_stream(const SiftAggSpec *const *specs, int nspecs, int narms);
extern bool sift_two_gen_fits(const TwoPlan *t, double cells, double groups);
extern bool sift_two_cohort_worth_stored(const TwoPlan *t, const List *stored_arms);

#endif							/* SIFT_AGG_TWO_PLAN_INT_H */
