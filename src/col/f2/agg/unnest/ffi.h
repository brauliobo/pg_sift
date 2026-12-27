#ifndef SIFT_COL_F2_AGG_UNNEST_FFI_H
#define SIFT_COL_F2_AGG_UNNEST_FFI_H

#include "postgres.h"
#include "agg/engine.h"
#include "core/store/ops.h"
#include "agg/exec/int.h"
#include "agg/filter/eval.h"
#include "agg/two/ffi.h"

struct SiftAggStarRun;
struct SiftScopeRouter;

/* One pass over the dimensions of star (NULL: the unnest reads no other relation); index NULL: heap is a sift_table, whose store gives the rows and the elements; router: the granules of
 * the index a scope route reads (NULL: all) */
extern void sift_agg_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
							   SiftAggScanStats *stats, struct SiftAggStarRun *star);

/* The arms of a cohort over one pull of the index (arms.c); alone[i]: the leaves of arm i did not fit the shared pull and it read its own after it */
struct SiftAggFuseCohort;
extern void sift_agg_unnest_run_arms(struct SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
/* The same in the participants of a parallel run, by the units each claims (col/f2/agg/unnest/morsel.c) */
extern const SiftStoreParOps sift_f2_unnest_par_ops;

extern bool sift_two_stream_specs(const SiftAggSpec *const *specs, int n);

#endif
