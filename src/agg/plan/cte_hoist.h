/*
 * agg/plan/cte_hoist.h - hoist uncorrelated aggregate/window ANY_SUBLINKs out of inlined shared CTEs (and their inlined dependencies) into materialized CTEs (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_HOIST_H
#define SIFT_AGG_PLAN_CTE_HOIST_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"

/* Return [target, parent, ..., top] (innermost-first), or list_make1(target) if top is NULL/not found */
extern List *sift_cte_ancestors(const Query *top, const Query *target);

/* Return [top, ..., parent, target] from innermost-first ancestors */
extern List *sift_cte_parents_top_first(const List *ancestors);

/*
 * Check whether the dependencies of a shared CTE body that raise are only inlined CTEs whose raising parts are hoistable uncorrelated ANY_SUBLINKs in WHERE,
 * adding those inlined CTE bodies to *eval_safe and setting *force_where_raises when any hoisted sub-select may raise.
 */
extern bool sift_cte_prepare_safe_queries(const Query *top, const Query *owner, const Query *body, const List *deps,
										  bool raises_below, const List *safe_queries, const List *hoisted_ctes,
										  List **eval_safe, bool *force_where_raises);

/* True when body's only raising expressions are hoistable uncorrelated WHERE ANY_SUBLINKs (with quiet testexpr) */
extern bool sift_cte_body_only_hoist_where_raises(const List *parents_top_first, const List *ancestors,
												  const Query *body, const List *safe_queries);

/* True when IN sub-select sl aggregates/windows (including nested top-N subqueries) or restated-drops, is non-volatile, and references nothing of its enclosing body */
extern bool sift_cte_hoistable(const SubLink *sl, bool restated);

/* Hoist sl->subselect into a CTEMaterializeAlways CTE named sift_hoisted_<n> and replace sl->subselect in-place with a scan of that CTE */
extern CommonTableExpr *sift_cte_hoist(SubLink *sl, int n);

/* Hoist eligible ANY_SUBLINKs from body and its inlined dependencies (same or outer WITH), returning the updated ctes list for owner */
extern List *sift_cte_hoist_in_body_and_deps(Query *top, const Query *owner, Query *body, const List *deps,
											 List *ctes, int *hoisted, List **hoisted_ctes);

/* Propagate unconditional reachability across materialized CTE chains and verify every group in need_uncond_groups is covered */
extern bool sift_cte_resolve_uncond_reach_ctes(List *uncond_reach_ctes, const List *mat_edge_ctes,
											   const List *mat_edge_deps, const List *need_uncond_groups);

/* Free a List of Lists without touching element nodes */
extern void sift_cte_free_list_of_lists(List *lists);

#endif							/* SIFT_AGG_PLAN_CTE_HOIST_H */
