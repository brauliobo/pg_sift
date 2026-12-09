/*
 * col/f2/cube/l1_meas.h - level-1 node cubes of a summary with SIFT_SMETA_L1_MEAS_ONLY (Format 2.1): measures only, no dims, rollups or dsets.
 */
#ifndef SIFT_COL_F2_CUBE_L1_MEAS_H
#define SIFT_COL_F2_CUBE_L1_MEAS_H

#include "col/f2/cube/meta.h"

static inline SiftScopeShape
sift_scope_meas_only_shape(SiftScopeShape s)
{
	return (SiftScopeShape) {
		.nmeas = s.nmeas,
		.float_meas = s.float_meas,
		.bin_meas = s.bin_meas,
		.minmax = s.minmax
	};
}

static inline bool
sift_scope_independent_slices(uint32 flags, int time_leaf)
{
	return (flags & (SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL)) == SIFT_SMETA_L1_MEAS_ONLY && time_leaf < 0;
}

/* True when L1 node cubes carry every group/set the query reads (always true in Format 2.0) */
static inline bool
sift_scope_l1_can_serve(const SiftScopeMeta *m, const SiftScopeQueryNeeds *q)
{
	if (!(m->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY))
		return true;
	return q != NULL && !q->distinct && q->has_need && q->need.dim_mask == 0;
}

#endif							/* SIFT_COL_F2_CUBE_L1_MEAS_H */
