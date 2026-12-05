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

/* What is wrong with a time stride section of a part of ngranules granules (its header, offsets from 0 up to its total, then that many strides); NULL when it is sound */
static inline const char *
sift_tstride_check(const char *sec, uint64 len, uint32 ngranules)
{
	SiftTStrideHeader h;
	uint32		prev = 0;

	if (len < sizeof(h))
		return "the time strides are shorter than their header";
	memcpy(&h, sec, sizeof(h));
	if (h.ngranules != ngranules || len != MAXALIGN(sizeof(h) + ((uint64) h.ngranules + 1) * sizeof(uint32)) + (uint64) h.total_strides * sizeof(SiftTimeStride))
		return "the time strides are not of the granules of the part";
	for (uint64 g = 0; g < (uint64) h.ngranules + 1; g++)
	{
		uint32		off;

		memcpy(&off, sec + sizeof(h) + g * sizeof(off), sizeof(off));
		if (off < prev || off > h.total_strides || (g == 0 && off != 0) || (g == h.ngranules && off != h.total_strides))
			return "the time strides of the granules do not ascend from 0 to their total";
		prev = off;
	}
	return NULL;
}

#endif
