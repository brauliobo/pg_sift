#ifndef SIFT_PREAGG_ENGINE_H
#define SIFT_PREAGG_ENGINE_H

#include "core/host.h"

typedef struct SiftPreaggSlot SiftPreaggSlot;

typedef struct SiftPreaggEngine
{
	MemoryContext cx;
	SiftPreaggSlot *slots;
	uint64		capacity;
	uint64		ngroups;
} SiftPreaggEngine;

typedef bool (*SiftPreaggKeyEqual)(const void *key, uint64 group);
typedef void (*SiftPreaggGroupInit)(const void *key, uint64 group);

extern uint64 sift_preagg_engine_group(SiftPreaggEngine *engine, uint64 hash, const void *key,
									   SiftPreaggKeyEqual equal, SiftPreaggGroupInit init, uint64 limit);
extern void sift_preagg_engine_clear(SiftPreaggEngine *engine);
extern uint64 sift_preagg_key_hash(uint8 nullmask, const int64 *key, int ndims);

static inline int
sift_preagg_key_cmp(uint8 xnull, const int64 *x, uint8 ynull, const int64 *y, int ndims)
{
	if (xnull != ynull)
		return xnull < ynull ? -1 : 1;
	for (int d = 0; d < ndims; d++)
		if (x[d] != y[d])
			return x[d] < y[d] ? -1 : 1;
	return 0;
}

#endif
