/*
 * col/f2/compact/wide.h - the wide values of a sift_table a compaction lets go: their extents are added to the blocks its manifest edit releases.
 */
#ifndef SIFT_F2_COMPACT_WIDE_H
#define SIFT_F2_COMPACT_WIDE_H

#include "col/f2/compact/dead.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/extent.h"

/* The wide values row r of rb refers to, added to v: the compaction drops the row */
extern void sift_compact_drop_row_wide(Relation rel, const SiftRowBuf *rb, int r, SiftExtVec *v);

/* The wide values of rows [r0, r1) of the granule in the columns the remap reads no more (dropped since the part was written) */
extern void sift_compact_drop_cols_wide(Relation rel, const SiftGranuleView *v, const SiftColRemap *remap, int r0, int r1, SiftExtent **rel_ext, int *nrel);

/* The wide values of the rows of input d the participants of a parallel compaction dropped, which they cannot hand back */
extern void sift_compact_par_drop_wide(Relation rel, uint32 part_id, const SiftPartDesc *d, DeadBits dead, SiftXidHorizonCache *hc, SiftExtent **rel_ext, int *nrel);

#endif							/* SIFT_F2_COMPACT_WIDE_H */
