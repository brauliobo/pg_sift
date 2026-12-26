#ifndef SIFT_PREAGG_IMAGE_H
#define SIFT_PREAGG_IMAGE_H

#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggImage SiftPreaggImage;

typedef struct SiftPreaggPriorImageRemap
{
	SiftPreaggImage *images;
	const SiftDictEnc *const *prior_dicts;
	const Bitmapset *local;
	int			ncols;
} SiftPreaggPriorImageRemap;

#endif
