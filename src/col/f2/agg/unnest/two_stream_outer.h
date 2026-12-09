#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_OUTER_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_OUTER_H

#include "col/f2/agg/unnest/two_stream_par.h"

typedef struct StreamOuterPlan
{
	const StreamPlan *plan;
	const TwoDirectInput *inputs;
	int8 key[32][SIFT_AGG_MAX_KEYS];
	uint32 strings;
	uint32 disjoint;
	uint32 distinct;
	uint32 f64;
	uint32 sums;
	uint32 counts;
	uint32 averages;
} StreamOuterPlan;

typedef struct StreamOuterBatch StreamOuterBatch;

extern bool sift_two_stream_outer_plan(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs, bool disjoint);
extern Size sift_two_stream_outer_size(const StreamOuterPlan *p);
extern StreamOuterBatch *sift_two_stream_outer_new(const StreamOuterPlan *p);
extern void sift_two_stream_outer_reset(StreamOuterBatch *b);
extern void sift_two_stream_outer_add(StreamOuterBatch *b, SiftVec *const *words, const StreamParResult *row, uint16 fact);
extern bool sift_two_stream_outer_emit(TwoFold *fold, const StreamOuterBatch *b, SiftVec *const *keys,
										   const SiftAggGenKeys *codes, uint32 coded);

#endif
