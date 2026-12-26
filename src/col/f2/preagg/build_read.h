#ifndef SIFT_PREAGG_BUILD_READ_H
#define SIFT_PREAGG_BUILD_READ_H

#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/image.h"

typedef struct SiftPreaggPartInput
{
	const SiftDerivedBase *base;
	const SiftPart *part;
	const SiftColRemap *remap;
	const SiftDerivedPredicate *predicate;
	const SiftDv *dv;
	SiftColDeltaPartMap *cd_map;
	Bitmapset  *local_dicts;
} SiftPreaggPartInput;

struct SiftDerivedListBuild;
struct SiftPreaggStream;

#endif
