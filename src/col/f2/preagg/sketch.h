#ifndef SIFT_PREAGG_SKETCH_H
#define SIFT_PREAGG_SKETCH_H

#include "col/f2/preagg/v2.h"
#include "col/kll.h"

struct SiftHll;

typedef union SiftPreaggSketch
{
	void	   *state;
	struct SiftHll *hll;
	SiftKll    *kll;
} SiftPreaggSketch;

extern bool sift_preagg_sketch_merge(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob,
									 uint32 len, MemoryContext cx);
#endif
