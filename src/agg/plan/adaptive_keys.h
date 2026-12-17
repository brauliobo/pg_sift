/*
 * agg/plan/adaptive_keys.h - runtime key-cardinality routing between a probe plan and a
 * one-pass collapsed aggregate plan over a shared materialized key-producing CTE.
 */
#ifndef SIFT_AGG_PLAN_ADAPTIVE_KEYS_H
#define SIFT_AGG_PLAN_ADAPTIVE_KEYS_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"

#include "core/compat.h"

typedef enum SiftAdaptiveBranch
{
	SIFT_ADAPTIVE_NONE = 0,
	SIFT_ADAPTIVE_SMALL,
	SIFT_ADAPTIVE_LARGE
} SiftAdaptiveBranch;

/* Branch role while planning an adaptive key-route Query (fast false outside adaptive planning). */
extern SiftAdaptiveBranch sift_agg_adaptive_branch(const PlannerInfo *root);

/*
 * When a multi-arm aggregate over a materialized key CTE was collapsed to a one-pass
 * Sift Aggregate alternative that lost to the original probe plan on estimated cost,
 * build and plan a Query that evaluates the key CTE once and routes at runtime based on
 * actual key cardinality vs expected probe cost. Returns NULL if adaptive routing does
 * not apply or does not retain a Sift Aggregate scan.
 */
extern PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS,
												   const Query *alt_snap,
												   MemoryContext cx,
												   MemoryContext caller,
												   const PlannedStmt *plain,
												   const PlannedStmt *rewritten,
												   bool (*runs_agg) (const PlannedStmt *));

#endif							/* SIFT_AGG_PLAN_ADAPTIVE_KEYS_H */
