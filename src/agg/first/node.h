/*
 * agg/first/node.h - Sift Distinct On, DISTINCT ON of the rows of any plan without the sort (UPPERREL_DISTINCT): the node reads the cheapest plan of its input once and keeps the first row of each
 * group by the ORDER BY in a hash (agg/first/first.h), so a table whose index is sorted by nothing the statement names, a select list of arrays or expressions and the columns of a join take the same path.
 * It serves the statements over a table the bound format owns; when ORDER BY is present, it sorts the groups before emitting them. A fixed LIMIT bounds the groups sent from each parallel participant.
 */
#ifndef SIFT_AGG_FIRST_NODE_H
#define SIFT_AGG_FIRST_NODE_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"

#include "agg/first/first.h"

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

#endif							/* SIFT_AGG_FIRST_NODE_H */
