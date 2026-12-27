#ifndef SIFT_AGG_DISTINCT_CACHE_H
#define SIFT_AGG_DISTINCT_CACHE_H

#include "core/host.h"

#define SIFT_DIST_CACHE_BYTES	64

typedef struct SiftDistCache
{
	uint64		hash;
	uint32		tag;
	uint32		len1;
	uint8		bytes[SIFT_DIST_CACHE_BYTES];
} SiftDistCache;

#endif
