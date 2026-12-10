#ifndef SIFT_PREAGG_INDEX_RANGE_H
#define SIFT_PREAGG_INDEX_RANGE_H

#include "col/f2/preagg/am.h"

typedef struct SiftPreaggRange
{
	uint32 ngranules;
	uint32 flags;
	uint32 format_flags;
	uint64 rows;
	uint64 len;
	uint64 buffer_offset;
} SiftPreaggRange;

extern const void *sift_preagg_build_range(Relation heap, const SiftDerivedBase *base,
										   const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
										   uint32 first, uint32 end, SiftDerivedBuild *build, SiftPreaggRange *range);
extern void sift_preagg_write_granule_range(Relation heap, Relation index, const SiftDerivedBase *base,
										   const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
										   uint32 first, uint32 end, SiftDerivedBuild *build);
typedef const void *(*SiftPreaggRangeRead)(const void *arg, int at);

extern void *sift_preagg_merge_ranges(Relation index, const SiftPreaggIndexSpec *spec,
									const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, uint64 *len);
extern void sift_preagg_write_ranges(Relation index, const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
									 const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, SiftDerivedBuild *build);

#endif
