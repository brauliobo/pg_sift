/*
 * agg/plan/cte_hoist.h - hoist uncorrelated aggregate/window ANY_SUBLINKs out of inlined shared CTEs (and their inlined dependencies) into materialized CTEs (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_CTE_HOIST_H
#define SIFT_AGG_PLAN_CTE_HOIST_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

#define SIFT_DEFERRED_LOC_BASE	(-100000)

#endif							/* SIFT_AGG_PLAN_CTE_HOIST_H */
