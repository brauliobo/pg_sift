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

typedef struct SiftAggPgQual SiftAggPgQual;

/* The clause is a Boolean PostgreSQL expression whose columns the input decodes (each one a column of a class the scan reads) */
extern bool sift_agg_pgqual_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);

/* The conjunction of the clauses of quals that need the executor (sift_agg_pgexpr_exec), made under ps in cx, which lives as long as the node; NULL when no clause does */
extern SiftAggPgExpr *sift_agg_pgqual_prepare(MemoryContext cx, PlanState *ps, const List *quals, bool ordered);

/* The conjunction of the quals, evaluated by prepared when it is not NULL (the one sift_agg_pgqual_prepare made of them); the columns they read are added to in, and src[slot] (filled by the caller for the columns of in once this returns) is what filter reads */
extern SiftAggPgQual *sift_agg_pgqual_open(MemoryContext cx, const List *quals, SiftAggInput *in, SiftAggPgExpr *prepared);

/* The rows of bs that the quals pass (an active row only): its mask, n_active and all_active are set; src[slot] is the vector of input column slot */
extern void sift_agg_pgqual_filter(SiftAggPgQual *q, SiftBatchSel *bs, const SiftVec *const *src);

#endif							/* SIFT_AGG_QUAL_PG_H */
