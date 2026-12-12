#ifndef SIFT_CORE_PAR_BUDGET_H
#define SIFT_CORE_PAR_BUDGET_H

#include "core/host.h"
#include "port/atomics.h"
#include "storage/spin.h"

#define SIFT_PAR_BUDGET_MIN_SLICE	((uint64) 64 * 1024)

typedef struct SiftParMemBudget
{
	uint64		total_budget;
	pg_atomic_uint32 active_workers;
	uint32		slots;
	pg_atomic_uint64 reserved_bytes;
	uint64		leader_bytes;
	uint64		slot_bytes;
	uint64		peak_reserved;
	uint32		generation;
	uint32		claimed;
	slock_t		lock;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParMemBudget;

StaticAssertDecl(sizeof(SiftParMemBudget) == PG_CACHE_LINE_SIZE,
				 "SiftParMemBudget occupies exactly one cache line");

static inline bool
sift_mem_fits(uint64 budget, uint64 held, uint64 growth)
{
	return held <= budget && growth <= budget - held;
}

static inline bool
sift_par_budget_init(SiftParMemBudget *b, uint64 total_budget, uint64 reserved_bytes)
{
	if (reserved_bytes > total_budget)
		return false;
	memset(b, 0, sizeof(*b));
	b->total_budget = total_budget;
	pg_atomic_init_u32(&b->active_workers, 0);
	pg_atomic_init_u64(&b->reserved_bytes, reserved_bytes);
	b->peak_reserved = reserved_bytes;
	SpinLockInit(&b->lock);
	return true;
}

static inline uint64
sift_par_budget_worker_limit(const SiftParMemBudget *b, uint32 slots, uint64 minimum)
{
	const uint64 reserved = pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes);
	const uint64 slice = slots > 0 ? (b->total_budget - reserved) / slots : 0;

	return slice >= minimum ? slice : 0;
}

static inline bool
sift_par_budget_reset(SiftParMemBudget *b)
{
	if (pg_atomic_read_u32(&b->active_workers) != 0 || b->generation == UINT32_MAX)
		return false;
	b->generation++;
	b->claimed = 0;
	b->peak_reserved = pg_atomic_read_u64(&b->reserved_bytes);
	return true;
}

static inline bool
sift_par_budget_close(SiftParMemBudget *b, uint32 launched)
{
	bool		ok;

	SpinLockAcquire(&b->lock);
	ok = launched >= b->claimed && launched <= b->slots;
	if (ok)
		b->slots = launched;
	SpinLockRelease(&b->lock);
	return ok;
}

/* A slot is held through partition output, independently of barrier membership. */
static inline bool
sift_par_budget_join(SiftParMemBudget *b, uint32 generation)
{
	bool		ok;
	uint32		active;

	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && b->claimed < b->slots && b->slot_bytes > 0;
	if (ok)
	{
		const uint64 reserved = pg_atomic_read_u64(&b->reserved_bytes) + (active + 1) * b->slot_bytes;

		Assert(reserved <= b->total_budget);
		b->claimed++;
		b->peak_reserved = Max(b->peak_reserved, reserved);
		pg_atomic_write_u32(&b->active_workers, active + 1);
	}
	SpinLockRelease(&b->lock);
	return ok;
}

static inline bool
sift_par_budget_leave(SiftParMemBudget *b, uint32 generation)
{
	bool		ok;
	uint32		active;

	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && active > 0;
	if (ok)
		pg_atomic_write_u32(&b->active_workers, active - 1);
	SpinLockRelease(&b->lock);
	return ok;
}

#endif
