/*
 * agg/plan/cte_hoist.h - hoist uncorrelated aggregate/window ANY_SUBLINKs out of inlined shared CTEs (and their inlined dependencies) into materialized CTEs (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_HOIST_H
#define SIFT_AGG_PLAN_CTE_HOIST_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

/* Return [target, parent, ..., top] (innermost-first), or list_make1(target) if top is NULL/not found */
extern List *sift_cte_ancestors(const Query *top, const Query *target);

/* Return [top, ..., parent, target] from innermost-first ancestors */
extern List *sift_cte_parents_top_first(const List *ancestors);

/*
 * Accept raising WHERE clauses of plain inlined dependencies on non-nullable paths. Add the checked
 * bodies to *eval_safe and carry their raising predicates into the shared CTE reader proof.
 */
extern bool sift_cte_prepare_safe_queries(const Query *top, const Query *owner, const Query *body, const List *deps,
										  bool raises_below, const List *safe_queries,
										  List **eval_safe, bool *force_where_raises);

/* True when body's only raising expressions are hoistable uncorrelated WHERE ANY_SUBLINKs (with quiet testexpr) */
extern bool sift_cte_body_only_hoist_where_raises(const List *parents_top_first, const List *ancestors,
												  const CommonTableExpr *target, const List *safe_queries);

extern bool sift_cte_has_agg_or_window(const Query *q);

/* True when body or an inlined dependency has an unhoistable correlated agg/window SubLink or LIMIT/OFFSET/SRF/volatile. */
extern bool sift_cte_needs_materialization(const Query *body, const List *deps, bool shared_multi);

/* A nonvolatile aggregate/window or restated IN sub-select that can move from target to just before it in owner's WITH */
extern bool sift_cte_hoistable(const SubLink *sl, bool restated, const Query *owner, const CommonTableExpr *target);

/* Hoist eligible ANY_SUBLINKs from body and its inlined dependencies (same or outer WITH) */
extern void sift_cte_hoist_in_body_and_deps(Query *top, Query *owner, const CommonTableExpr *target, const List *deps,
											 int *hoisted);

/* Propagate unconditional reachability across materialized CTE chains and record one path per required group */
extern bool sift_cte_resolve_uncond_reach_ctes(const List *uncond_reach_ctes, const List *mat_edge_ctes,
											   const List *mat_edge_deps, const List *need_uncond_groups, List **barriers);

/* Free a List of Lists without touching element nodes */
extern void sift_cte_free_list_of_lists(List *lists);

#define SIFT_DEFERRED_LOC_BASE	(-100000)

extern bool sift_cte_join_needs_deferred_fence(const PlannerInfo *root);

#endif							/* SIFT_AGG_PLAN_CTE_HOIST_H */
