/*
 * agg/two/plan_int.h - the state of the planning of one two-level aggregate, shared by agg/two/plan.c (the arms, the outer aggregate, the path) and agg/two/label.c (what EXPLAIN says).
 */
#ifndef SIFT_AGG_TWO_PLAN_INT_H
#define SIFT_AGG_TWO_PLAN_INT_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/fuse/fuse.h"

typedef struct TwoArm
{
	RelOptInfo *rel;			/* the sub-select of the arm in the outer statement */
	PlannerInfo *sub;
	List	   *cols;			/* of each column of the outer FROM item, the expression of the arm's target list it is */
	List	   *id;				/* the group expression of the arm that is the unique row id */
	Path	   *path;			/* the subquery scan of the arm over its Sift Aggregate path, whose tuple is a cell */
} TwoArm;

typedef enum TwoDimKind
{
	TWO_DIM_INNER = 0,
	TWO_DIM_SPINE_LEFT = 1,
	TWO_DIM_LEFT = 2
} TwoDimKind;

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
	TwoDim		dim[SIFT_STAR_MAX_DIMS];
	List	   *post_quals;		/* the WHERE above LEFT JOINs: tested on each joined row */
	int			ncols;
	int			narms;
	TwoArm		arm[SIFT_AGG_FUSE_MAX_ARMS];
	SiftAggSpec *spec;			/* the outer aggregate: its columns are the inputs */
	List	   *inputs;			/* the expression of each input over the columns of the FROM item */
	List	   *scan_tlist;		/* the keys, then the aggregates */
	List	   *group_exprs;
	bool		sorted;			/* the groups can leave in the order of the GROUP BY: no grouping sets, and a sort operator for every key */
	List	   *sort;			/* of each key of the GROUP BY: its column of the group tuple, sort operator, collation and nulls_first */
	char	   *why;			/* the first reason the statement is no two-level aggregate */
	uint8		tables_mode;	/* bit 0: exact arm_tables match; bit 1: matching with optional 1-row lateral omitted */
	bool		candidate;		/* an arm is a Sift Aggregate scan: a refusal of the arms is worth reporting (a statement whose arms the scan does not answer names none) */
} TwoPlan;

/* The FROM item of the arms and the outer dimensions of the input of the outer aggregate (agg/two/spine.c) */
extern bool sift_two_from(TwoPlan *t);
/* True when rti in sub is a single-subquery LEFT JOIN LATERAL (... LIMIT 1) with no OFFSET/setOps/rowMarks */
extern bool sift_two_optional_lateral(const PlannerInfo *sub, Index rti);
/* True when rti in sub is an optional LEFT JOIN RHS (lateral LIMIT 1 or non-lateral JOIN_LEFT RHS) */
extern bool sift_two_optional_left_join(const PlannerInfo *sub, Index rti);
/* The shortest unique row id in sub's GROUP BY, or NIL (agg/two/disjoint.c) */
extern List *sift_two_row_id(PlannerInfo *sub);
/* 1-based output column of arm_idx that is a single non-null unique row id, or 0 (agg/two/disjoint.c) */
extern int	sift_two_arm_id_attno(const TwoPlan *t, int arm_idx);
/* Bitmask of arms provably outer-group-disjoint from all other arms; fills *arm_id_attnos (agg/two/disjoint.c) */
extern uint32 sift_two_disjoint_arms(const TwoPlan *t, List **arm_id_attnos);
/* the Vars of e are columns of the FROM item (0), of dim k (k + 1), or -1 if mixed / unknown */
extern int	sift_two_side(const TwoPlan *t, Node *e);
/* Rewrite plan references to outer dim Vars into OUTER_VAR / INNER_VAR slots and pack dims private list (agg/two/spine.c) */
extern List *sift_two_pack_dims(List *dims_raw, int narms, List *custom_plans, List **inputs);

/*
 * n with each placeholder the node computes as its expression: one that no outer join nulls (the grouping sets and pulled-up sub-selects mark them), or a strict expression of the
 * arms' columns, which is NULL on a row of the spine no cell matched as the placeholder is
 */
extern Node *sift_two_phvs(Node *n, TwoPlan *t);
/* n has a placeholder (an expression walker) */
extern bool sift_two_has_phv(Node *n, void *context);

/* The labels of EXPLAIN (agg/two/int.h TwoLabel) of the planned aggregate, as String nodes */
extern List *sift_two_labels(const TwoPlan *t);

#endif							/* SIFT_AGG_TWO_PLAN_INT_H */
