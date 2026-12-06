/*
 * agg/unnest/exists_lookup.h - lookup-table rewrite and runtime InitPlan array validation for EXISTS over jsonb_to_recordset:
 * turns eligible JOIN, strict LEFT JOIN, and IN (SELECT ...) lookup filters into e.col = ANY(ARRAY(SELECT ...)) so PostgreSQL
 * plans the lookup as an uncorrelated InitPlan and Sift evaluates set membership at execution/rescan time.
 */
#ifndef SIFT_AGG_UNNEST_EXISTS_LOOKUP_H
#define SIFT_AGG_UNNEST_EXISTS_LOOKUP_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/plan/int.h"

/*
 * Rewrite eligible EXISTS (SELECT ... FROM jsonb_to_recordset(...) e ...) subqueries that filter against a lookup table
 * (JOIN, strict LEFT JOIN, IN (SELECT ...)) into e.col = ANY(ARRAY(SELECT ...)). Returns true if any rewrite applies.
 */
extern bool sift_agg_exists_lookup_rewrite(Query *q, bool apply);

/*
 * True if node n contains a PARAM_EXEC that belongs to sp->parParam (a column/expression of the outer fact row).
 */
extern bool sift_agg_exists_has_subplan_param(const Node *n, const SubPlan *sp);

/*
 * Validate every PARAM_EXEC inside clause (from EXISTS sub-select sub): each must be a safe uncorrelated InitPlan of sub
 * (appended to *inits, deduplicated by plan_id), a safe InitPlan of p->root, or a parent-query outer parameter. Returns false
 * if any parameter is unsafe or unrecognized.
 */
extern bool sift_agg_exists_collect_inits(const AggPlan *p, const PlannerInfo *sub, const SubPlan *sp,
										  const Node *clause, List **inits);

/* Total plan cost of the adopted InitPlans in inits. */
extern Cost sift_agg_exists_inits_cost(const PlannerInfo *root, const List *inits);

#endif							/* SIFT_AGG_UNNEST_EXISTS_LOOKUP_H */
