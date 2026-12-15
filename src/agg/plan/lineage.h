/*
 * agg/plan/lineage.h - the conjuncts of an IN sub-select of an inlined shared CTE that the CTE it reads already keeps its rows by (agg/plan/cte.c).
 */
#ifndef SIFT_AGG_PLAN_LINEAGE_H
#define SIFT_AGG_PLAN_LINEAGE_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"

/*
 * A shared CTE written inline may restate, in an IN or EXISTS sub-select over a CTE, the condition that CTE already keeps its rows by. Each conjunct of the sub-select that the
 * rows of that CTE satisfy by their lineage is dropped, and the sub-select then reads the CTE alone; true when one was. ctes: the CTEs of the WITH before the body.
 */
extern bool sift_agg_cte_drop_restated(SubLink *sl, List *ctes);
extern bool sift_agg_cte_drop_restated_at(SubLink *sl, List *ctes, int level);
/* Walk q and drop restated CTE-lineage conjuncts from IN/EXISTS sublinks so downstream EXISTS/UNION/LATERAL/FILTER rewrites compose cleanly. */
extern bool sift_agg_cte_lineage_rewrite(Query *q);

#endif							/* SIFT_AGG_PLAN_LINEAGE_H */
