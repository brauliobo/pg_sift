/*
 * agg/lateral_keys.h - the parts of the query that runs a LATERAL sub-select cut to its first row once for each key of the rows before it, where PostgreSQL runs it for each row
 * (agg/lateral_plan.h):
 *
 *   SELECT outputs, keys FROM (SELECT DISTINCT the outer columns it reads FROM fact [, its element, its dimensions] WHERE their own conditions [and others]) k CROSS JOIN LATERAL
 *   (the sub-select over the columns of k) s
 */
#ifndef SIFT_AGG_LATERAL_KEYS_H
#define SIFT_AGG_LATERAL_KEYS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/join/shape.h"

/* The columns of the relations one level up that the sub-select reads, as Vars of them; NIL when it reads none, a system column or a relation further up */
extern List *sift_agg_outer_cols(Query *sub);
/* true when cols is non-empty, every probe in probes is a Var, and every column of cols matches a probe */
extern bool sift_agg_outer_cols_match(List *cols, List *probes);
/* The sub-select (a copy) and an expression of the planner with the columns cols lists as the columns of the query of the keys: relation 1, one level up in the sub-select */
extern Query *sift_agg_key_cols_query(const Query *sub, List *cols);
extern Query *sift_agg_lift_outer_cols(const Query *sub, const Index *map);
extern Node *sift_agg_key_cols(Node *n, List *cols);
/* The relations the probes of cols belong to and the join conditions tying them together */
extern List *sift_agg_key_rels(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *cols);
extern List *sift_agg_key_ties(PlannerInfo *root, List *rels);
/* The relation of a sub-select query named name, lateral or not, with the names of its outputs */
extern RangeTblEntry *sift_agg_subquery_rte(Query *sub, const char *name, bool lateral);
/* The columns of a condition of root as the relations map (indexed by relid) names them; ok unset when it reads another relation, a parameter, a sub-plan or a placeholder */
extern Node *sift_agg_remap_columns(Node *n, const Index *map, bool *ok);
/*
 * SELECT DISTINCT cols FROM rels (the fact table first, a function of its rows, other relations) WHERE their own conditions and quals (in the terms of root), those that read rels alone:
 * the others keep more keys. NULL when a function of rels reads a relation outside them
 */
extern Query *sift_agg_keys_query(PlannerInfo *root, List *rels, List *quals, List *cols);
extern void sift_agg_keys_order(Query *q, List *cols, List *keys, List *probes, const Path *scan);
/* Add a filtering inner/semi base relation r from an earlier dimension to *rels if safe and tied to *rels */
extern void sift_agg_keys_add_scope_rel(PlannerInfo *root, int r, List **rels);
/* Append selective, safe earlier inner/semi filtering dimensions to rels for sift_keys */
extern List *sift_agg_key_filter_rels(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *rels);
/* The keys of the rows of rels (the fact table first) the query of the keys gives: at most the distinct values of the columns cols */
extern double sift_agg_keys_rows(PlannerInfo *root, List *rels, List *cols);
/* Appends non-raising inner/semi filter dims of sh (other than at) whose join conditions depend only on rels */
extern List *sift_agg_keys_filter_dims(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *rels);
/* Probe expression guarded by gate quals: returns probe when gates hold, else NULL. */
extern const Node *sift_agg_gated_probe(const Node *probe, List *gates);

#endif							/* SIFT_AGG_LATERAL_KEYS_H */
