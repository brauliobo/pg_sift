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

static inline bool
sift_preagg_sketch_spec_ok(const SiftPreaggSketchSpec *spec, int ncols)
{
	if (spec->leaf >= ncols || spec->pad != 0 || spec->kind < SIFT_PSK_HLL32 || spec->kind > SIFT_PSK_KLL_TIMESTAMP)
		return false;
	return spec->kind < SIFT_PSK_KLL ? spec->k == 0 : spec->k >= SIFT_KLL_K_MIN && spec->k <= SIFT_KLL_K_MAX;
}

extern bool sift_preagg_sketch_exact(const SiftPreaggSketchSpec *spec, const SiftColIn *col,
									const SiftDictEnc *dict, int n);
extern void sift_preagg_sketch_add(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const SiftColIn *col,
								   const SiftDictEnc *dict, int row, MemoryContext cx);
extern bool sift_preagg_sketch_merge(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob,
									 uint32 len, MemoryContext cx);
extern SiftPreaggSketchRef sift_preagg_sketch_write(const SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec,
												   SiftPartBuf *data);

#endif
