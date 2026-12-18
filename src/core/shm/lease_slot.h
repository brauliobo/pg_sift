/*
 * core/shm/lease_slot.h - shared published-slot helpers for inline (core/shm/lease.c)
 * and dynamic DSA (core/shm/tid_dyn.c) TID vblock leases.
 */
#ifndef SIFT_SHM_LEASE_SLOT_H
#define SIFT_SHM_LEASE_SLOT_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/proc.h"

#include "core/locator.h"
#include "core/shm/manifest.h"

typedef enum SiftTidSlotObs
{
	SIFT_TID_OBS_DONE = 0,
	SIFT_TID_OBS_RETRY,
	SIFT_TID_OBS_IDLE_CLAIMED,
} SiftTidSlotObs;

static inline bool
sift_tid_slot_is_idle(uint32 owner)
{
	return owner != SIFT_TID_LEASE_CLAIMING && (owner & SIFT_TID_LEASE_IDLE) != 0;
}

static inline bool
sift_tid_slot_reserve(SiftShmTidLease *l, uint32 expected)
{
	return pg_atomic_read_u32(&l->owner) == expected &&
		pg_atomic_compare_exchange_u32(&l->owner, &expected, SIFT_TID_LEASE_CLAIMING);
}

static inline void
sift_tid_slot_publish(SiftShmTidLease *l, const RelFileLocator *loc, uint64 *seq)
{
	*seq = pg_atomic_add_fetch_u64(&l->seq, 1);
	sift_locator_store_relaxed(&l->locator, loc);
	pg_atomic_write_u64(&l->lo, 0);
	pg_write_barrier();
	pg_atomic_write_u32(&l->owner, (uint32) MyProcNumber + 1);
}

static inline void
sift_tid_slot_retire(SiftShmTidLease *l)
{
	pg_write_barrier();
	pg_atomic_write_u32(&l->owner, 0);
}

static inline SiftTidSlotObs
sift_tid_slot_observe(SiftShmTidLease *l, const RelFileLocator *loc, uint64 *floor)
{
	uint64		seq = pg_atomic_read_u64(&l->seq),
				lo;
	uint32		owner;
	bool		mine;

	pg_read_barrier();
	if ((owner = pg_atomic_read_u32(&l->owner)) == 0)
		return SIFT_TID_OBS_DONE;
	pg_read_barrier();
	mine = RelFileLocatorEquals(sift_locator_load_relaxed(&l->locator), *loc);
	lo = pg_atomic_read_u64(&l->lo);
	pg_read_barrier();
	if (owner == SIFT_TID_LEASE_CLAIMING || pg_atomic_read_u64(&l->seq) != seq)
		return SIFT_TID_OBS_RETRY;
	if (mine && sift_tid_slot_is_idle(owner))
	{
		if (!pg_atomic_compare_exchange_u32(&l->owner, &owner, SIFT_TID_LEASE_CLAIMING))
			return SIFT_TID_OBS_RETRY;
		return SIFT_TID_OBS_IDLE_CLAIMED;
	}
	if (mine)
		*floor = Min(*floor, lo);
	return SIFT_TID_OBS_DONE;
}

#endif							/* SIFT_SHM_LEASE_SLOT_H */
