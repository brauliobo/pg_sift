/*
 * agg/plan/cte_hoist.h - hoist uncorrelated aggregate/window ANY_SUBLINKs out of inlined shared CTEs (and their inlined dependencies) into materialized CTEs (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_HOIST_H
#define SIFT_AGG_PLAN_CTE_HOIST_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

/*
 * Accept raising WHERE clauses of plain inlined dependencies on non-nullable paths. Add the checked
 * bodies to *eval_safe and carry their raising predicates into the shared CTE reader proof.
 */
extern bool sift_cte_prepare_safe_queries(const Query *top, const Query *owner, const Query *body, const List *deps,
										  bool raises_below, const List *safe_queries,
										  List **eval_safe, bool *force_where_raises);

/* True when body or an inlined dependency has an unhoistable correlated agg/window SubLink or LIMIT/OFFSET/SRF/volatile. */
extern bool sift_cte_needs_materialization(const Query *body, const List *deps, bool shared_multi);

/* Hoist eligible ANY_SUBLINKs from body and its inlined dependencies (same or outer WITH) */
extern void sift_cte_hoist_in_body_and_deps(Query *top, Query *owner, const CommonTableExpr *target, const List *deps,
											 int *hoisted);

#define SIFT_DEFERRED_LOC_BASE	(-100000)

extern bool sift_cte_join_needs_deferred_fence(const PlannerInfo *root);

#endif							/* SIFT_AGG_PLAN_CTE_HOIST_H */
