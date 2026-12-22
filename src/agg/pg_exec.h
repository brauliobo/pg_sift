/*
 * agg/pg_exec.h - the expressions of a spec that only the node that runs the scan can evaluate: a hashed
 * sub-plan (x NOT IN (SELECT ..)) and the output of an InitPlan (x = ANY (ARRAY (SELECT ..))). PostgreSQL starts them
 * under the PlanState of the node, so the node prepares them when it begins (BeginCustomScan): its sub-plans are its
 * own, EXPLAIN shows them and the executor ends them with the statement.
 */
#ifndef SIFT_AGG_PG_EXEC_H
#define SIFT_AGG_PG_EXEC_H

#include "postgres.h"

#include "nodes/execnodes.h"

#include "agg/engine.h"
#include "agg/expr/pg.h"

typedef struct SiftAggExec
{
	PlanState  *ps;
	SiftAggPgExpr *qual;			/* the clauses of SiftAggSpec.vqual that need the executor, as one conjunction (NULL: none) */
	SiftAggPgExpr *qual_uncast;
	SiftAggPgExpr **item;		/* of each item of SiftAggSpec.pgexpr, its expression when it needs the executor, else NULL */
	ExprState  *heap_qual;		/* SiftAggExt.heap_where, the test of a row an unnest reads again from the heap (NULL: none) */
	struct SiftAggKeyExpr **joined;	/* of each expression of the joined rows (SiftAggExt.jexpr), the same; NULL when none needs it */
	SiftAggPgExpr **map_joined;		/* cached ExecutorState expressions for map_preagg (SiftAggExt.jexpr) across rescans */
	SiftAggPgExpr **map_resid;		/* cached ExecutorState expressions for map_preagg (SiftAggExt.resid) across rescans */
} SiftAggExec;

/* An expression context of the node, which heap_qual is evaluated in: its sub-plans and the outputs of its InitPlans are the node's (FreeExprContext when the scan ends) */
extern ExprContext *sift_agg_exec_context(const SiftAggSpec *spec);

#endif							/* SIFT_AGG_PG_EXEC_H */
