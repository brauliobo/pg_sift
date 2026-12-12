#ifndef SIFT_STRUCT_EPOCH_H
#define SIFT_STRUCT_EPOCH_H

#include "core/host.h"

typedef struct SiftStructEpochStats
{
	uint64 samples;
	uint64 checked;
	uint64 conflicts;
	uint64 reader_blocked;
	uint64 replay_blocked;
	uint64 meta_locks;
	uint64 registrations;
	uint64 overflows;
} SiftStructEpochStats;

extern SiftStructEpochStats sift_struct_epoch_stats;
extern bool sift_struct_epoch_enter(Relation rel);
extern bool sift_struct_epoch_hold(Relation rel, MemoryContext owner);
extern void sift_struct_epoch_leave(Relation rel);
extern bool sift_struct_epoch_attach(void);
extern uint64 sift_struct_epoch_advance(uint64 persisted);
extern uint64 sift_struct_epoch_floor(Relation rel);

#endif
