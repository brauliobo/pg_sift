/*
 * col/f2/agg/scan.h - the entries of the aggregate scan of a Format 2.0 relation (col/f2/agg/scan.c) that the zone, order, par and hybrid tables of f2_store_ops*.c give the engine (core/store/ops.h).
 */
#ifndef SIFT_COL_F2_AGG_SCAN_H
#define SIFT_COL_F2_AGG_SCAN_H

#include "postgres.h"

#include "agg/engine.h"

extern SiftAggFold *sift_agg_fold_begin(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, Snapshot snap, SiftAggScanStats *stats, SiftAggRecheck recheck, void *recheck_arg);
extern const SiftAggFoldCol *sift_agg_fold_cols(const SiftAggFold *f, int *n);
extern void sift_agg_fold_batch_scored(SiftAggFold *f, const uint64 *tid, const uint64 *live, const uint64 *maybe, const void *views, const float4 *score, int n,
									   bool (*vm_trusted) (void *arg), void *vm_arg);
extern void sift_agg_fold_end(SiftAggFold *f);
extern SiftAggScan *sift_agg_scan_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap,
									  SiftAggScanStats *stats, struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg);
extern void sift_agg_scan_run_ext(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip,
								 const struct SiftScopeRouter *router, SiftAggScanStats *stats, struct SiftAggStarRun *star, SiftAggChunkFn next_chunk, void *chunk_arg);
extern void sift_agg_scan_plan_stream(SiftAggScan *s, const struct SiftScopeRouter *router, Size bytes, void (*emit) (void *, const struct SiftParPlan *), void *arg);
extern void sift_agg_scan_morsel_stream(SiftAggScan *s, bool (*lookup) (void *, uint64), void *arg);
extern void sift_agg_scan_morsel_set_cdview(SiftAggScan *s, SiftParCdViewRead read_fn, void *arg);
extern void sift_agg_scan_plan(SiftAggScan *s, const struct SiftScopeRouter *router, struct SiftParPlan *out);
extern void sift_agg_scan_morsel_begin(SiftAggScan *s, const uint64 *staged_dead, uint32 nstaged);
extern void sift_agg_scan_morsel(SiftAggScan *s, struct SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n);
extern void sift_agg_scan_unmatched(SiftAggScan *s);
extern void sift_agg_scan_end(SiftAggScan *s);
/* The zones of index attribute attno in the units of plan (col/f2/agg/unit_zones.c); false for a scan of a sift_table */
extern bool sift_agg_scan_zones(SiftAggScan *s, const struct SiftParPlan *plan, AttrNumber attno, struct SiftUnitZone *out);
extern void sift_agg_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap,
							   const struct SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep);
extern void sift_agg_scan_table(const SiftAggSpec *spec, SiftAggGroup *g, Relation rel, const struct SiftStoreQuals *quals, Snapshot snap, const uint64 *skip,
							   int nskip, SiftAggScanStats *stats, struct SiftAggStarRun *star, SiftAggChunkFn next_chunk, void *chunk_arg);
extern void sift_agg_scan_run_arms(struct SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap);

#endif							/* SIFT_COL_F2_AGG_SCAN_H */
