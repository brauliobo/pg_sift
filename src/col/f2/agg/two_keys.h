#ifndef SIFT_TWO_KEYS_H
#define SIFT_TWO_KEYS_H

#include "agg/star/run.h"

extern void sift_two_put_int(SiftVec *v, uint32 n, int64 value);
extern void sift_two_put_payload(const SiftStarDim *dim, uint32 row1, int pay, SiftVec *v, uint32 n);
extern bool sift_two_payload_equal(const SiftStarDim *dim, uint32 left, uint32 right, uint32 pay_mask);

#endif
