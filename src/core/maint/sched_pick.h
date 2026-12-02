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
extern void sift_maint_idx_init(SiftMaintShmem *m);
extern void sift_maint_idx_insert(SiftMaintShmem *m, int i);
extern void sift_maint_idx_remove(SiftMaintShmem *m, int i);
extern int sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score);
extern uint32 sift_maint_rel_bucket(Oid db, Oid rel);
extern int sift_maint_db_dir_find(const SiftMaintShmem *m, Oid db);
extern bool sift_maint_has_cold_idx(const SiftMaintShmem *m, Oid db, TimestampTz now);
extern bool sift_maint_due_soon_idx(const SiftMaintShmem *m, Oid db, TimestampTz horizon);

#endif
