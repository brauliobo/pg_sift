#ifndef SIFT_PREAGG_DISTINCT_H
#define SIFT_PREAGG_DISTINCT_H

#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggDistinct
{
	uint8		n;
	uint8		cap;
	bool		over;
	int64	   *vals;
	uint8	   *bm;
} SiftPreaggDistinct;

extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint8 count);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);

#endif
