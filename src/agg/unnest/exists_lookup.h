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
extern bool sift_agg_exists_lookup_rewrite(Query *q);

/*
 * True if node n contains a PARAM_EXEC that belongs to sp->parParam (a column/expression of the outer fact row).
 */
extern bool sift_agg_exists_has_subplan_param(const Node *n, const SubPlan *sp);

#endif							/* SIFT_AGG_UNNEST_EXISTS_LOOKUP_H */
