#ifndef SIFT_MAINT_SCHED_PICK_H
#define SIFT_MAINT_SCHED_PICK_H

#include "core/maint/sched.h"

#include "datatype/timestamp.h"

typedef enum PickMode
{
	PICK_BEST,
	PICK_FAIR,
	PICK_UNSERVED,
	PICK_STARVED
} PickMode;

extern bool sift_maint_runnable(const SiftMaintSlot *s, Oid db, bool allow_cold, TimestampTz now);
extern int sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now, PickMode mode);
extern bool sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now);

#endif
