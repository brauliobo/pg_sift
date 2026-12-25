#ifndef SIFT_COL_F2_AGG_PREAGG_LIVE_INT_H
#define SIFT_COL_F2_AGG_PREAGG_LIVE_INT_H

#include "col/f2/agg/preagg_internal.h"

bool		sift_preagg_live_dim_transform(SiftPreaggDimKind dk, int64 *x, bool *null);
bool		sift_preagg_elem_patch_matches_group(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
												 const SiftColDeltaPatch *p);
bool		sift_preagg_elem_live_replay_row(const SiftF2GranOffer *o, const SiftGranuleView *v,
											 const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
											 SiftPreaggGran *gran, uint32 *cell_cap, uint16 row);

#endif
