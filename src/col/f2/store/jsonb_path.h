#ifndef SIFT_F2_JSONB_PATH_H
#define SIFT_F2_JSONB_PATH_H

#include "col/granule/granule.h"

static inline bool
sift_f2_path_tag_exact(uint8 tag)
{
	return tag == 0 || tag == SIFT_COLTAG_JNULL || tag == SIFT_COLTAG_ROOTKEY;
}

extern bool sift_f2_path_granule_exact(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftVariantExcSummary *exc);

#endif
