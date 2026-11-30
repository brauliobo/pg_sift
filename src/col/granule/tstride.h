#ifndef SIFT_GRANULE_TSTRIDE_H
#define SIFT_GRANULE_TSTRIDE_H

#include "core/host.h"

#define SIFT_TSTRIDE_ROWS		256

/* The least and the greatest time of 256 rows of a granule (SEC_GRANULE_TSTRIDE: a header, the first stride of each granule, then the strides) */
typedef struct SiftTimeStride
{
	int64		time_min;
	int64		time_max;
} SiftTimeStride;

StaticAssertDecl(sizeof(SiftTimeStride) == 16, "SiftTimeStride is 16 bytes");

typedef struct SiftTStrideHeader
{
	uint32		ngranules;
	uint32		total_strides;
} SiftTStrideHeader;

#endif
