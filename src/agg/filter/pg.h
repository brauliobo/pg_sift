/*
 * agg/filter/pg.h - the clause of an aggregate's FILTER (WHERE ..) from the quals the planner of Sift Aggregate makes of it: the forms of the quals of the scan (a column and a constant compared, IN of
 * constants, IS [NOT] NULL) and ORs of them (the rows of an OR are the union of the rows of its arms), each over an attribute of the index (INDEX_VAR), to the SiftClause that agg/filter/eval.h evaluates. The planner calls sift_agg_clause_make, which adds the columns the clause reads to
 * SiftAggSpec.fcol (the vectors the scan hands the group after those of the aggregates, sift_agg_spec_fvec) and gives the canonical bytes that tell one clause from another; the executor calls
 * sift_agg_clause_bind on the spec it unpacked. A constant the column does not compare with as an integer, a double or bytes (a date against a timestamp, whose comparison is of another unit) is refused.
 */
#ifndef SIFT_AGG_FILTER_PG_H
#define SIFT_AGG_FILTER_PG_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/params.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"

#include "agg/engine.h"
#include "agg/bytes.h"
#include "agg/filter/eval.h"

extern bool sift_agg_clause_make(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
/* the same for the quals of a statement whose node binds the values of its $n as constants before it binds the clause (sift_agg_bind_params): $n stands for a constant of its type */
extern bool sift_agg_clause_make_params(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
/* the same for element test clauses that may evaluate runtime array parameters (InitPlan PARAM_EXEC or PARAM_EXTERN) at execution time */
extern bool sift_agg_clause_make_exec(MemoryContext cx, const List *quals, SiftAggSpec *spec, ParamListInfo params, EState *estate, bool allow_unbound, SiftClause *out);
/* The aggregate with the FILTER of a, that the executor evaluates, as CASE WHEN filter THEN arg END of the same aggregate: NULL for an aggregate it does not fold (DISTINCT, ORDER BY, several arguments, a filter of native clauses) */
extern Aggref *sift_agg_filter_fold(Aggref *a);
/* the digits after the point of a numeric(p, s) of the type modifier (s of numeric(p, s), negative too) */
extern int	sift_agg_numeric_typmod_scale(int32 typmod);
extern bool sift_agg_clause_bind(MemoryContext cx, const List *quals, const SiftAggSpec *spec, SiftClause *out);

#endif							/* SIFT_AGG_FILTER_PG_H */
