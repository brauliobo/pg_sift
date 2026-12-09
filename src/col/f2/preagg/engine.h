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

#endif
