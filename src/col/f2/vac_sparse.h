/*
 * col/f2/vac_sparse.h - hoisted global sparse VACUUM discovery and SEC_TID_HASH batch probing (col/f2/write.c)
 */
#ifndef SIFT_COL_F2_VAC_SPARSE_H
#define SIFT_COL_F2_VAC_SPARSE_H

#include "postgres.h"

#include "access/genam.h"
#include "utils/rel.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/pend.h"
#include "col/f2/part/format.h"
#include "col/f2/vacuum/vm.h"

typedef void (*SiftSparseRecordFn) (void *arg, SiftPendDelRec rec);

/*
 * Scan the heap's dirty VM set once globally; when ndirty_blocks <= SIFT_SPARSE_VACUUM_BLOCKS and at most 1/16 of the heap, and dead TIDs fit maint_mem / 4,
 * materialize sorted global dead TIDs and return true; false early when the dead TIDs of the first dirty blocks, projected over all of them, overflow that budget.
 */
extern bool sift_vac_sparse_collect(const SiftVmDirtySet *vm, IndexBulkDeleteCallback callback, void *callback_state,
									uint64 **out_tids, int *out_ntids);

/* Sorted range [from, to) of tids within [lo, hi]. */
extern void sift_vac_sparse_range(const uint64 *tids, int ntids, uint64 lo, uint64 hi, int *from, int *to);

/* Check column-delta remapped TIDs for part d against sorted global sparse_tids; lazily loads and returns part/dir/masks when a DV check is needed so the caller can reuse them. */
extern void sift_vac_sparse_remaps(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d,
								   const SiftCdRemapMap *rm, const uint64 *sparse_tids, int sparse_ntids,
								   SiftPart **part_p, SiftGranuleDesc **dir_p, const SiftDvMask **masks_p,
								   SiftSparseRecordFn record, void *arg);

/* Whether granule g's [tid_min, tid_max] + blk_bloom (or col_delta remaps) may hold any TID in part_tids[0..npart_tids). */
extern bool sift_vac_sparse_granule_hits(const SiftCdRemapMap *rm, const SiftVmDirtySet *vm, const SiftPartDesc *d,
										 const SiftTidIndexEntry *t, uint32 g, const uint64 *part_tids, int npart_tids);

/* Batch-probe SEC_TID_HASH in hash-bucket order under BAS_VACUUM / sift_maint_ring and verify matching TIDs per granule. */
extern void sift_vac_sparse_probe_hash(Relation rel, const SiftPart *part, const SiftPartDesc *d, const SiftGranuleDesc *dir,
									   const SiftDvMask *masks, const SiftCdRemapMap *rm, const uint64 *tids, int ntids,
									   SiftSparseRecordFn record, void *arg, uint64 *probes_done);

#endif							/* SIFT_COL_F2_VAC_SPARSE_H */
