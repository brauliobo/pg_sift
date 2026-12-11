#ifndef SIFT_PREAGG_DISTINCT_H
#define SIFT_PREAGG_DISTINCT_H

#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggDistinct
{
	uint16		n;
	uint16		cap;
	bool		packed;
	bool		over;
	uint16		bm_bytes;
	int64	   *vals;
	uint8	   *bm;
} SiftPreaggDistinct;

extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint8 count);
extern uint32 sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
										  uint8 *mult, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
extern SiftPreaggDistRef sift_preagg_distinct_remap(SiftPartBuf *dist, const SiftPreaggDistRef *ref,
												   const uint8 *bytes, const SiftDictEnc *dict);

#endif
