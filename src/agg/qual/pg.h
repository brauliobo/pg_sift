/*
 * agg/qual/pg.h - SiftAggPgQual: the quals of the scan (SiftAggSpec.vqual) that no scan key says and the machine of agg/vexpr/vexpr.h does not run: LIKE, ILIKE and ~ of any pattern, IS DISTINCT FROM, = ANY and
 * <> ALL, CASE, a SQL or PL function, an arbitrary operator, a stable function (date_trunc of a timestamptz, to_char) - any Boolean expression over the columns the scan decodes, evaluated by
 * PostgreSQL's executor (agg/expr/pg.h) for the rows of a batch that the zone maps, the scan keys and the native predicates have left. An unknown is not a pass, as for a filter.
 * The clauses are over the columns of the relation as Vars of varno SIFT_AGG_BQ_RELID (agg/qual/bqual.h).
 */
#ifndef SIFT_AGG_QUAL_PG_H
#define SIFT_AGG_QUAL_PG_H

#include "postgres.h"

#include "agg/qual/bqual.h"
#include "agg/expr/pg.h"

/* The clause is a Boolean PostgreSQL expression whose columns the input decodes (each one a column of a class the scan reads) */
extern bool sift_agg_pgqual_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);

/* The conjunction of the clauses of quals that need the executor (sift_agg_pgexpr_exec), made under ps in cx, which lives as long as the node; NULL when no clause does */
extern SiftAggPgExpr *sift_agg_pgqual_prepare(MemoryContext cx, PlanState *ps, const List *quals, bool ordered);

#endif							/* SIFT_AGG_QUAL_PG_H */
