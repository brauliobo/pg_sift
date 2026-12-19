/*
 * col/f2/preagg/cube_dims.c - the dimensions of a preaggregate cube, compared by leaf and kind
 */
#include "col/f2/preagg/cube_dims.h"

int
sift_preagg_cube_find_dim(const SiftPreaggCubeDesc *cd, uint16 leaf, uint8 kind)
{
	for (int i = 0; i < cd->ndims; i++)
		if (cd->dim_leaf[i] == leaf && cd->dim_kind[i] == kind)
			return i;
	return -1;
}

bool
sift_preagg_cube_dims_subset(const SiftPreaggCubeDesc *sub, const SiftPreaggCubeDesc *sup)
{
	if (sub->ndims > sup->ndims)
		return false;
	for (int i = 0; i < sub->ndims; i++)
		if (sift_preagg_cube_find_dim(sup, sub->dim_leaf[i], sub->dim_kind[i]) < 0)
			return false;
	return true;
}
