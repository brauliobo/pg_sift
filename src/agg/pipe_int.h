/*
 * agg/pipe_int.h - internal batch and payload helpers shared by agg/pipe.c and agg/pipe_payload.c.
 */
#ifndef SIFT_AGG_PIPE_INT_H
#define SIFT_AGG_PIPE_INT_H

#include "agg/pipe.h"

struct SiftAggPipeBatch
{
	SiftVec    *vec;			/* [nslots] */
	uint64	   *valid;			/* [nslots * SIFT_VEC_WORDS] */
	uint64	   *nan;			/* [nslots * SIFT_VEC_WORDS] the NaN rows of the numeric slots that have any */
	char	  **data;			/* [nslots] the values of the slots this batch owns */
	uint16		root_idx[SIFT_VEC_LEN]; /* row of lvl[0] each row came from, when pre_mask != 0 */
	SiftBatchSel own;
	SiftBatchSel *bs;
};

extern SiftAggPipeBatch *sift_agg_pipe_batch_new(SiftAggPipe *p, int own_from);
extern SiftAggPipeBatch *sift_agg_pipe_level_of(SiftAggPipe *p, int l);
extern void sift_agg_pipe_gather_payload(SiftAggPipe *p, int d, const SiftStarDim *dim, SiftAggPipeBatch *b, const uint32 *dim_row, uint32 n);
extern void sift_agg_pipe_null_payload(SiftAggPipe *p, int d, const SiftStarDim *dim, SiftAggPipeBatch *b, uint32 n);
extern void sift_agg_pipe_pairs_of(const SiftAggPipe *p, SiftAggPipeBatch *nb, const SiftAggPipeBatch *b, int own, const uint32 *idx, uint32 m);
extern SiftAggPipeBatch *sift_agg_pipe_pairs_batch(SiftAggPipe *p, int d, const SiftAggPipeBatch *b, const uint32 *idx, const uint32 *dim_row, uint32 m);

#endif
