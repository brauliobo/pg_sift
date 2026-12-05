#ifndef SIFT_L0_BATCH_CODEC_H
#define SIFT_L0_BATCH_CODEC_H

#include "col/f2/l0/slab.h"

extern bool sift_l0_encode_batches(const SiftRowBuf *rb, StringInfo *recs, int *nrecs);
extern void sift_l0_decode_batch(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 tid);
extern void sift_l0_batch_tid_bounds(Relation rel, const SiftL0BatchHeader *b, const SiftPartSpec *spec, SiftRowBuf **scratch, uint64 *tid_min, uint64 *tid_max);

#endif
