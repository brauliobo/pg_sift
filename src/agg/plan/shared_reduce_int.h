/*
 * agg/plan/shared_reduce_int.h - internal types for fact-side shared reduction (shared_reduce.c, shared_reduce_build.c).
 */
#ifndef SIFT_AGG_PLAN_SHARED_REDUCE_INT_H
#define SIFT_AGG_PLAN_SHARED_REDUCE_INT_H

#include "postgres.h"

#include "nodes/parsenodes.h"

typedef enum SharedAggKind
{
	SR_NONE = 0,
	SR_SUM,
	SR_COUNT,
	SR_AVG,
	SR_MINMAX,
	SR_DIST_KEY,
	SR_DIST_UNIQUE
} SharedAggKind;

typedef struct SharedArm
{
	Index		ref_rti;
	Query	   *orig;
	Index		fact_rti;
	bool		has_dim;
	Expr	   *dim_key;
	Oid			join_eqop;
	Node	   *dim_from;
	Node	   *dim_quals;
	List	   *cols;
} SharedArm;

typedef struct SharedAggItem
{
	Aggref	   *orig;
	SharedAggKind kind;
	int			state_col;
	int			state_col2;
	AttrNumber	dist_fact_att;
} SharedAggItem;

typedef struct SharedReduce
{
	Query	   *q;
	Index		setop_rti;
	Query	   *setop;
	CommonTableExpr *fact_cte;
	int			fact_cte_idx;
	int			narms;
	SharedArm  *arms;
	int			ncols;
	bool	   *is_fact_col;
	AttrNumber *fact_att_of;
	AttrNumber	key_attno;
	List	   *dim_gcols;
	List	   *fact_gcols;
	List	   *aggs;
	List	   *state_aggs;
	int			copies_col;
	bool		ok;
} SharedReduce;

extern bool sift_shared_reduce_apply(SharedReduce *sr);
extern Node *sift_shared_flatten_join_vars(Node *n, const List *rtable);

#endif
