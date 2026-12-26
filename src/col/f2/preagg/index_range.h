#ifndef SIFT_PREAGG_INDEX_RANGE_H
#define SIFT_PREAGG_INDEX_RANGE_H

#include "col/f2/preagg/am.h"

typedef struct SiftPreaggRange
{
	uint32 first;
	uint32 ngranules;
	uint32 granule_rows;
	uint32 flags;
	uint32 format_flags;
	uint64 rows;
	uint64 len;
	uint64 buffer_offset;
} SiftPreaggRange;

typedef bool (*SiftPreaggRangeStage)(void *arg, const void *data, SiftPreaggRange range);

typedef struct SiftPreaggRangeSink
{
	SiftPreaggRangeStage stage;
	void *arg;
} SiftPreaggRangeSink;

typedef struct SiftPreaggDirtyRange
{
	int			part_idx;
	uint32		first;
	uint32		end;
	int			prior_idx;
} SiftPreaggDirtyRange;

typedef struct SiftPreaggSplitOut
{
	SiftDerivedRecord *carried;
	int			ncarried, carried_cap;
	SiftDerivedRecord *deferred;
	int			ndeferred, deferred_cap;
	SiftPreaggDirtyRange *dirty;
	int			ndirty, dirty_cap;
	SiftDerivedRecord *priors;
	int			npriors, priors_cap;
} SiftPreaggSplitOut;

#endif
