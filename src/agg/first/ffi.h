#ifndef SIFT_AGG_FIRST_FFI_H
#define SIFT_AGG_FIRST_FFI_H

#include "postgres.h"
#include "access/attnum.h"
#include "executor/tuptable.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"

#define SIFT_AGG_FIRST_MAX_COLS	32

/* the columns of the tuple the groups and the order are of, with the operators of the statement */
typedef struct SiftAggFirstKeys
{
	int			nkey;
	AttrNumber	key_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_eqop[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_coll[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_sortop[SIFT_AGG_FIRST_MAX_COLS];
	bool		key_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
	int			nord;
	AttrNumber	ord_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			ord_sortop[SIFT_AGG_FIRST_MAX_COLS];
	Oid			ord_coll[SIFT_AGG_FIRST_MAX_COLS];
	bool		ord_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
	int			nsort;
	AttrNumber	sort_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			sort_op[SIFT_AGG_FIRST_MAX_COLS];
	Oid			sort_coll[SIFT_AGG_FIRST_MAX_COLS];
	bool		sort_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
} SiftAggFirstKeys;

extern PGDLLIMPORT const CustomScanMethods sift_agg_first_plan_methods;

/* a plan that keeps one row of each group of its DISTINCT ON keys: PostgreSQL's Unique or Sift Distinct On, with the keys as columns of its input (d is written only for such a plan) */
typedef struct SiftAggDistinctOn
{
	const Plan *input;
	int			nkey;
	const AttrNumber *key_att;
	const Oid  *key_eqop;
	const Oid  *key_coll;
	SiftAggFirstKeys first;		/* the keys and the order of Sift Distinct On; empty for Unique */
} SiftAggDistinctOn;

extern bool sift_agg_distinct_on(const Plan *p, SiftAggDistinctOn *d);
extern void sift_agg_first_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);

#endif
