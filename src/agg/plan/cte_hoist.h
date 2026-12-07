/*
 * agg/plan/cte_hoist.h - hoist uncorrelated aggregate/window ANY_SUBLINKs out of inlined shared CTEs (and their inlined dependencies) into materialized CTEs (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_HOIST_H
#define SIFT_AGG_PLAN_CTE_HOIST_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"

/*
 * Check whether the dependencies of a shared CTE body that raise are only inlined CTEs whose raising parts are hoistable uncorrelated ANY_SUBLINKs in WHERE,
 * adding those inlined CTE bodies to *eval_safe and setting *force_where_raises when any hoisted sub-select may raise.
 */
extern bool sift_cte_prepare_safe_queries(const Query *owner, const Query *body, const List *deps, bool raises_below,
										  const List *safe_queries, List **eval_safe, bool *force_where_raises);

/* True when IN sub-select sl aggregates/windows (including nested top-N subqueries) or restated-drops, is non-volatile, and references nothing of its enclosing body */
extern bool sift_cte_hoistable(const SubLink *sl, bool restated);

/* Hoist sl->subselect into a CTEMaterializeAlways CTE named sift_hoisted_<n> and replace sl->subselect in-place with a scan of that CTE */
extern CommonTableExpr *sift_cte_hoist(SubLink *sl, int n);

/* Hoist eligible ANY_SUBLINKs from body and its inlined dependencies in ctes, returning the updated CTE list with hoisted CTEs placed before their reader */
extern List *sift_cte_hoist_in_body_and_deps(Query *body, const List *deps, List *ctes, int *hoisted);

#endif							/* SIFT_AGG_PLAN_CTE_HOIST_H */
