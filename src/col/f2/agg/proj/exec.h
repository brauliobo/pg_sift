/*
 * col/f2/agg/proj/exec.h - the executor side of the choice of a projection (col/f2/agg/proj/proj.h) for a Sift Aggregate node: when a pre-aggregate (SIFT_PROJ_AGG) stands for some of the base parts of the relation
 * under the statement's snapshot and costs less than scanning them, the groups come from its cells for those parts and from the relation for the rest: the parts it does not stand for, the slabs
 * and the rows the snapshot has deleted since a part was projected. The answer is the one the scan gives, row for row, for a sift_col index and a sift_table alike.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_EXEC_H
#define SIFT_COL_F2_AGG_PROJ_EXEC_H

#include "agg/engine.h"
#include "core/store/ops.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/agg/proj/proj.h"
#include "col/f2/proj/proj.h"

/* Translate a SiftAggSpec + host predicates into a SiftAggProjQuery; false when unsupported by projections. */
extern bool sift_agg_proj_query_of(const SiftAggProjHost *h, const SiftAggSpec *spec, SiftAggProjQuery *q);

/* false: no projection answers the statement, read the relation (nothing was changed); true: the groups are in out, allocated in cx. h->preds are the statement's predicates. */
extern bool sift_agg_proj_serve_agg(const SiftAggProjHost *h, const SiftAggSpec *spec, MemoryContext cx, SiftProjResult *out);

/* The same for a Sift Aggregate node over a sift_col index: the host and its predicates are made from the index, its heap and the keys of the scan */
extern bool sift_agg_proj_serve(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, MemoryContext cx, SiftProjResult *out);

/* The same for a Sift Aggregate node over a sift_table: the host is the table, which has no heap, and its predicates are those of keys */
extern bool sift_agg_proj_serve_table(const SiftAggSpec *spec, Relation rel, ScanKey keys, int nkeys, Snapshot snap, MemoryContext cx, SiftProjResult *out);

/* The next group as the Datums of the keys then the aggregates; false after the last */
extern bool sift_agg_proj_next(SiftProjResult *r, Datum *values, bool *isnull);

/* Planner-time read-only SIFT_PROJ_AGG match and size estimate for costing and inline EXPLAIN */
extern bool sift_agg_proj_plan_agg(Oid relid, bool is_table, const SiftAggSpec *spec, SiftProjPlanEst *out);

#endif							/* SIFT_COL_F2_AGG_PROJ_EXEC_H */
