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

extern bool sift_cte_probe_once_open(void);
extern void sift_cte_probe_once_end(bool opened_before);

#endif							/* SIFT_AGG_PLAN_CTE_POLICY_H */
