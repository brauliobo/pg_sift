#ifndef SIFT_L0_BATCH_CODEC_H
#define SIFT_L0_BATCH_CODEC_H

#include "col/f2/l0/slab.h"

typedef struct SiftL0TidScratch
{
	uint8		nonempty[(PG_INT16_MAX + 1) / 8];
	uint32		children[BLCKSZ];
} SiftL0TidScratch;

extern bool sift_l0_encode_batches(const SiftRowBuf *rb, StringInfo *recs, int *nrecs);
extern void sift_l0_decode_batch(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 tid);
extern void sift_l0_decode_batch_cols(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 tid, const bool *want_cols);
extern void sift_l0_batch_tids(Relation rel, const SiftL0BatchHeader *b, const SiftPartSpec *spec, uint64 *tids);
extern void sift_l0_batch_tid_bounds(Relation rel, const SiftL0BatchHeader *b, const SiftPartSpec *spec, uint64 *tid_min, uint64 *tid_max);

#endif
