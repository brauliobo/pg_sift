#ifndef SIFT_COL_F2_AGG_UNNEST_FFI_H
#define SIFT_COL_F2_AGG_UNNEST_FFI_H
#include "postgres.h"
#include "agg/engine.h"
#include "core/store/ops.h"
#include "agg/exec/int.h"
#include "agg/ext.h"
#include "agg/two/ffi.h"
struct SiftAggStarRun;
struct SiftScopeRouter;
extern void sift_agg_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
							   SiftAggScanStats *stats, struct SiftAggStarRun *star);
struct SiftAggFuseCohort;
extern void sift_agg_unnest_run_arms(struct SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
extern const SiftStoreParOps sift_f2_unnest_par_ops;
extern bool sift_two_stream_specs(const SiftAggSpec *const *specs, int n);
#endif
