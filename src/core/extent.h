#ifndef SIFT_CORE_EXTENT_H
#define SIFT_CORE_EXTENT_H

#include "core/host.h"

typedef struct SiftExtent
{
	BlockNumber start;
	uint32		nblocks;
} SiftExtent;

/* A list of extents that grows as it is added to */
typedef struct SiftExtVec
{
	SiftExtent *ext;
	int			n;
	int			cap;
} SiftExtVec;

#endif
