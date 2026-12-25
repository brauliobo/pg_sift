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
	uint64		last_hash;
	uint64		last_group;		/* 1-based cached group id, 0 if empty */
} SiftPreaggEngine;

#ifdef SIFT_TESTING
extern int64 sift_preagg_engine_probes;
#endif

#endif
