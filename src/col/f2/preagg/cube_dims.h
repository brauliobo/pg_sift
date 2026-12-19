/*
 * col/f2/preagg/cube_dims.h - the dimensions of a preaggregate cube, compared by leaf and kind
 */
#ifndef SIFT_PREAGG_CUBE_DIMS_H
#define SIFT_PREAGG_CUBE_DIMS_H

#include "col/f2/preagg/v2.h"

int			sift_preagg_cube_find_dim(const SiftPreaggCubeDesc *cd, uint16 leaf, uint8 kind);
/* Every dimension of sub is one of sup */
bool		sift_preagg_cube_dims_subset(const SiftPreaggCubeDesc *sub, const SiftPreaggCubeDesc *sup);

#endif
