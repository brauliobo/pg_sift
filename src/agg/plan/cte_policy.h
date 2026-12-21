/*
 * agg/plan/cte_policy.h - CTE materialization and deferred-baseline policy checks (agg/plan/cte_policy.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_POLICY_H
#define SIFT_AGG_PLAN_CTE_POLICY_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "utils/selfuncs.h"

#include "agg/plan/cte_scan.h"

/* Keep multi-table non-scope dimension CTEs materialized across lateral/unnest consumers. */
extern bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w);

/*
 * Probe each ordered index column's actual range once across the arms planned until the end call; begin returns
 * false inside an open scope. Nested planner calls pass sift_cte_probe_once_open() from their start to end, which
 * closes only a scope opened after it, so the planner hook can also call it on error.
 */
extern bool sift_cte_probe_once_begin(void);
extern bool sift_cte_probe_once_open(void);
extern void sift_cte_probe_once_end(bool opened_before);

/* True if any Sift-scanned fact relation has a valid non-Sift index on a column restricted in parse. */
extern bool sift_cte_fact_has_competing_index(const PlannedStmt *stmt, const Query *parse);

#endif							/* SIFT_AGG_PLAN_CTE_POLICY_H */
