#ifndef SIFT_COL_F2_AGG_PREAGG_LIVE_INT_H
#define SIFT_COL_F2_AGG_PREAGG_LIVE_INT_H

#include "col/f2/agg/preagg_internal.h"

bool		sift_preagg_elem_patch_matches_group(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
												 const SiftColDeltaPatch *p);

#endif
