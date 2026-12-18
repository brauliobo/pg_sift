/*
 * agg/plan/cte_policy.h - CTE materialization and deferred-baseline policy checks (agg/plan/cte_policy.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_POLICY_H
#define SIFT_AGG_PLAN_CTE_POLICY_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"

#include "agg/plan/cte_scan.h"

/* Keep multi-table non-scope dimension CTEs materialized across lateral/unnest consumers. */
extern bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w);

/* True if any Sift-scanned fact relation has a valid non-Sift index on a column restricted in parse. */
extern bool sift_cte_fact_has_competing_index(const PlannedStmt *stmt, const Query *parse);

#endif							/* SIFT_AGG_PLAN_CTE_POLICY_H */
