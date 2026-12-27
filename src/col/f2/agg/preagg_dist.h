/*
 * col/f2/agg/preagg_dist.h - 3-tier COUNT(DISTINCT) resolution (cube dimension, constant granule zone, or stored distinct set) shared by map_preagg.c and two_preagg.c.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_DIST_H
#define SIFT_COL_F2_AGG_PREAGG_DIST_H

#include "col/f2/agg/preagg.h"

typedef enum DistSrc
{
	DIST_SRC_NONE = 0,
	DIST_SRC_DIM,
	DIST_SRC_ZONE_CONST,
	DIST_SRC_LIST
} DistSrc;

extern const SiftZone *sift_agg_preagg_read_zones(const SiftF2GranOffer *o, MemoryContext pcx, int phys);

static inline bool
sift_agg_preagg_zone_const(const SiftZone *z, uint32 nrows, int64 *zval)
{
	if (z->nnull == nrows)
		return false;
	*zval = z->min;
	return true;
}

#endif							/* SIFT_COL_F2_AGG_PREAGG_DIST_H */
