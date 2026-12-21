#ifndef SIFT_AGG_COST_RANGE_JOIN_INTERNAL_H
#define SIFT_AGG_COST_RANGE_JOIN_INTERNAL_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

extern bool sift_agg_range_join_list_vals(PlannerInfo *root, RangeTblEntry *rte, int resno, bool allow_null, List **out);
extern const Var *sift_agg_range_join_strip_var(const Node *n);
extern bool sift_agg_range_join_dim_range_consts(PlannerInfo *root, const Var *rng, List **out);
extern bool sift_agg_range_join_clause_vars(const Node *clause, Index relid, const Var **col_out, const Var **rng_out);

#endif
