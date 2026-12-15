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

extern int	sift_agg_preagg_find_dim_kind(const SiftPreaggCubeDesc *cd, int leaf, SiftPreaggDimKind kind);
extern int	sift_agg_preagg_find_cal_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
										 int raw_leaf, int phys_leaf,
										 int64 target_stride, int64 origin, bool date_source);
extern bool sift_agg_preagg_row_dim_leaf(const SiftF2GranOffer *o, uint16 part_leaf);
extern bool sift_agg_preagg_zone_const_col_ok(const SiftF2GranOffer *o, int raw_leaf, int phys_leaf);
extern bool sift_agg_preagg_zone_const_part_ok(const SiftF2GranOffer *o, int raw_leaf, int phys_leaf);
extern bool sift_agg_preagg_bind_dist_attr(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
										   int raw_leaf, int phys_leaf, bool is_str,
										   bool col_zone_ok, bool allow_list,
										   SiftKeyDict *ddict, uint8 *mode_out, int *idx_out);
extern int	sift_agg_preagg_dist_score(const uint8 *dist_mode, int naggs);
extern const SiftZone *sift_agg_preagg_read_zones(const SiftF2GranOffer *o, MemoryContext pcx, int phys);
extern bool sift_agg_preagg_dist3_cells_ok(const SiftF2GranOffer *o, MemoryContext pcx,
										   const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
										   const uint32 *cells, uint32 ncells,
										   int naggs, const uint8 *dist_mode, const int *dist,
										   const bool *dist_str, const uint8 *bin_mask,
										   const SiftPreaggPredBind *pbind,
										   const SiftZone **dist_zones, bool *dist_zones_done);
extern bool sift_agg_preagg_dist3_gran_ok(const SiftF2GranOffer *o, MemoryContext pcx,
										  const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
										  int naggs, const uint8 *dist_mode, const int *dist,
										  const bool *dist_str, const uint8 *bin_mask,
										  const SiftPreaggPredBind *pbind,
										  const SiftZone **dist_zones, bool *dist_zones_done);

static inline bool
sift_agg_preagg_zone_const(const SiftZone *z, uint32 nrows, int64 *zval)
{
	if (z->nnull == nrows)
		return false;
	*zval = z->min;
	return true;
}

#endif							/* SIFT_COL_F2_AGG_PREAGG_DIST_H */
