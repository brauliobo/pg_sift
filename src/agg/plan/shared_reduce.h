/*
 * agg/plan/shared_reduce.h - factor a shared fact-side aggregate out of a UNION ALL over a shared CTE with independent dimension joins (agg/plan/shared_reduce.c).
 */
#ifndef SIFT_AGG_PLAN_SHARED_REDUCE_H
#define SIFT_AGG_PLAN_SHARED_REDUCE_H

#include "postgres.h"

#include "nodes/parsenodes.h"

extern bool sift_agg_shared_fact_reduce(Query *q);

#endif
