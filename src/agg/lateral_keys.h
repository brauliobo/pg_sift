/*
 * agg/lateral_keys.h - the parts of the query that runs a LATERAL sub-select cut to its first row once for each key of the fact rows, where PostgreSQL runs it for each row (agg/lateral_plan.h):
 *
 *   SELECT outputs, keys FROM (SELECT DISTINCT the fact columns it reads FROM fact WHERE the fact's own conditions) k CROSS JOIN LATERAL (the sub-select over the columns of k) s
 */
#ifndef SIFT_AGG_V6_LATERAL_KEYS_H
#define SIFT_AGG_V6_LATERAL_KEYS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

/* The columns of relation fact (one level up) that the sub-select reads, as Vars of fact; NIL when it reads none, a system column or another relation outside itself */
extern List *sift_v6_fact_cols(Query *sub, Index fact);
/* The sub-select (a copy) and an expression of the planner with the columns of fact that cols lists as the columns of the query of the keys: relation 1, one level up in the sub-select */
extern Query *sift_v6_key_cols_query(const Query *sub, Index fact, List *cols);
extern Node *sift_v6_key_cols(Node *n, Index fact, List *cols);
/* The relation of a sub-select query named name, lateral or not, with the names of its outputs */
extern RangeTblEntry *sift_v6_subquery_rte(Query *sub, const char *name, bool lateral);
/* The keys of the rows of fact its own conditions keep: those rows, at most the distinct values of the columns cols */
extern double sift_v6_fact_keys(PlannerInfo *root, const RelOptInfo *fact, List *cols);

#endif							/* SIFT_AGG_V6_LATERAL_KEYS_H */
