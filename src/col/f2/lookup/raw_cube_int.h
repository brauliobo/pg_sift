/*
 * col/f2/lookup/raw_cube_int.h - The raw cube dimension map that the SEC_LOOKUP_RAW_CUBE builder (raw_cube.c) and the
 * cube matcher and remapper (raw_cube_remap.c) share.
 */
#ifndef SIFT_LOOKUP_RAW_CUBE_INT_H
#define SIFT_LOOKUP_RAW_CUBE_INT_H

#include "col/f2/lookup/raw_cube.h"

typedef struct RawCubeMap
{
	int8		fk_dim;
	int8		raw_dim[2];
	int8		bypass_dim;
	int8		out_to_raw[SIFT_PREAGG_MAX_DIMS];
} RawCubeMap;

extern bool sift_raw_cube_same_payload(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b);
extern bool sift_raw_cube_dims_subset(const SiftPreaggCubeDesc *sub, const SiftPreaggCubeDesc *sup);
extern bool sift_raw_cube_map_build(const SiftPreaggCubeDesc *out_cd, const SiftDerivedListHdr *h,
									int base_ncols, SiftPreaggCubeDesc *raw_cd, RawCubeMap *m);
extern bool sift_raw_cube_source_view(const SiftPreaggPlan *raw_plan, int base_ncols, int n_raw,
									  const SiftPreaggPart *stored, SiftPreaggPart *view,
									  int8 (*dim_from)[SIFT_PREAGG_MAX_DIMS]);
extern int	sift_lookup_raw_cell_cmp(const void *a, const void *b);

#endif							/* SIFT_LOOKUP_RAW_CUBE_INT_H */
