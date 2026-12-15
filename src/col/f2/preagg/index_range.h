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
typedef const void *(*SiftPreaggRangeRead)(const void *arg, int at);

typedef struct SiftPreaggRangeSink
{
	SiftPreaggRangeStage stage;
	void *arg;
} SiftPreaggRangeSink;

static inline uint64
sift_preagg_batch_target(uint64 budget)
{
	return Min(Max(budget / 4, UINT64_C(65536)), UINT64_C(4) << 20);
}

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

extern void sift_preagg_split_dirty_part(Relation index, const SiftDerivedBase *base,
										 const SiftPreaggIndexSpec *spec,
										 const SiftDerivedSourcePart *source, int part_idx,
										 const SiftDerivedLedger *previous, uint32 resume_granule,
										 bool *prefix_stale, SiftPreaggSplitOut *out);
extern void sift_preagg_build_range(Relation heap, Relation index, const SiftDerivedBase *base,
								   const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
								   uint32 first, uint32 end, SiftDerivedBuild *build, const SiftPreaggRangeSink *sink);
extern void *sift_preagg_merge_ranges(Relation index, const SiftPreaggIndexSpec *spec,
									  const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, uint64 *len);
extern void sift_preagg_write_ranges(Relation index, const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
									 const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, SiftDerivedBuild *build);

#endif
