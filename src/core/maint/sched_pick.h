#ifndef SIFT_MAINT_SCHED_PICK_H
#define SIFT_MAINT_SCHED_PICK_H

#include "core/hash.h"
#include "core/maint/pool.h"
#include "core/maint/sched.h"

#include "datatype/timestamp.h"

typedef enum PickMode
{
	PICK_BEST,
	PICK_FAIR,
	PICK_UNSERVED,
	PICK_STARVED
} PickMode;

#define SIFT_MAINT_DEFER_DBS_MAX 64

typedef struct SiftMaintDeferDbs
{
	Oid			db[SIFT_MAINT_DEFER_DBS_MAX];
	int			n;
	bool		overflow;
	bool		cold_exhausted;
	uint32		overflow_probes;
	uint64		overflow_bloom[8];
	Oid			skip;			/* a database that gets no new worker, whatever its tier */
	TimestampTz ready_by;
} SiftMaintDeferDbs;


/* The tests the picker applies to a queued slot (its deadline, the hold of its relation, a claim it would step on, the derived permits), taken once for a look at the whole queue */
typedef struct SiftMaintAdmission
{
	uint32		claims[4 * SIFT_MAINT_MAX_WORKERS];
	uint32		mask;
	int			derived_avail;
	TimestampTz now;
} SiftMaintAdmission;

extern void sift_maint_admission(const SiftMaintShmem *m, TimestampTz now, SiftMaintAdmission *a);
/* The first of those tests queued slot i fails, read only: SIFT_SKIP_DEBOUNCE (its deadline is ahead), PAUSED, PEER or CAP_REACHED; SIFT_SKIP_NONE when only a worker (or the pacer, for P2 and P3) is missing */
extern SiftMaintSkip sift_maint_admission_blocker(const SiftMaintShmem *m, const SiftMaintAdmission *a, int i);
extern int sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, bool borrow_incr, TimestampTz now, PickMode mode, const SiftMaintDeferDbs *defer);
extern int sift_maint_pick_derived_incr(const SiftMaintShmem *m, TimestampTz now, const SiftMaintDeferDbs *defer);
extern bool sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now);
extern void sift_maint_idx_init(SiftMaintShmem *m);
extern void sift_maint_idx_insert(SiftMaintShmem *m, int i);
extern void sift_maint_idx_remove(SiftMaintShmem *m, int i);
extern int sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score);
extern int sift_maint_db_dir_acquire(SiftMaintShmem *m, Oid db);
extern void sift_maint_db_dir_release(SiftMaintShmem *m, int idx);
extern bool sift_maint_due_soon_idx(const SiftMaintShmem *m, Oid db, TimestampTz horizon);

#endif
