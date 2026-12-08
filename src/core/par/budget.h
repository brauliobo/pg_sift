/*
 * core/par/budget.h - query-global shared memory budget for parallel execution.
 *
 * Shared between PostgreSQL parallel workers (embedded in DSM headers) and backend compute
 * threads (core/par/morsel.c). Every participant receives a dynamically scaled slice
 * `available_budget / active_workers`, preventing N * work_mem OOM spikes across both scan
 * and merge phases.
 */
#ifndef SIFT_CORE_PAR_BUDGET_H
#define SIFT_CORE_PAR_BUDGET_H

#include "core/host.h"
#include "port/atomics.h"

#define SIFT_PAR_BUDGET_MIN_SLICE	((uint64) 64 * 1024)

typedef struct SiftParMemBudget
{
	uint64		total_budget;			/* query-global memory cap (e.g. get_hash_memory_limit()) */
	pg_atomic_uint32 active_workers;	/* participants currently executing */
	uint32		pad;
	pg_atomic_uint64 reserved_bytes;	/* shared DSM / chunk pool bytes already committed */
	pg_atomic_uint64 live_bytes;		/* current sum of worker-local reported bytes */
	pg_atomic_uint64 peak_bytes;		/* query-global high-water mark (live + reserved) */
	uint64		pad2[3];
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParMemBudget;

StaticAssertDecl(sizeof(SiftParMemBudget) == PG_CACHE_LINE_SIZE,
				 "SiftParMemBudget occupies exactly one cache line");

static inline void
sift_par_budget_init(SiftParMemBudget *b, uint64 total_budget, uint64 reserved_bytes)
{
	memset(b, 0, sizeof(*b));
	b->total_budget = Max(total_budget, SIFT_PAR_BUDGET_MIN_SLICE);
	pg_atomic_init_u32(&b->active_workers, 0);
	pg_atomic_init_u64(&b->reserved_bytes, reserved_bytes);
	pg_atomic_init_u64(&b->live_bytes, 0);
	pg_atomic_init_u64(&b->peak_bytes, reserved_bytes);
}

static inline uint32
sift_par_budget_join(SiftParMemBudget *b)
{
	return pg_atomic_fetch_add_u32(&b->active_workers, 1) + 1;
}

static inline void
sift_par_budget_leave(SiftParMemBudget *b)
{
	uint32		cur = pg_atomic_read_u32(&b->active_workers);

	while (cur > 0 && !pg_atomic_compare_exchange_u32(&b->active_workers, &cur, cur - 1))
		;
}

/* Current per-worker budget slice: (total_budget - reserved_bytes) / active_workers */
static inline uint64
sift_par_budget_worker_limit(const SiftParMemBudget *b, uint32 planned_participants, uint64 min_slice)
{
	const uint32 active = pg_atomic_read_u32((pg_atomic_uint32 *) &b->active_workers);
	const uint32 denom = Max(Max(active, planned_participants), 1U);
	const uint64 reserved = pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes);
	const uint64 avail = b->total_budget > reserved ? b->total_budget - reserved : b->total_budget / 4;
	const uint64 slice = avail / denom;

	return Max(slice, Max(min_slice, SIFT_PAR_BUDGET_MIN_SLICE));
}

static inline void
sift_par_budget_note(SiftParMemBudget *b, uint64 old_bytes, uint64 new_bytes)
{
	uint64		live;
	uint64		total;
	uint64		peak;

	if (new_bytes >= old_bytes)
		live = pg_atomic_fetch_add_u64(&b->live_bytes, new_bytes - old_bytes) + (new_bytes - old_bytes);
	else
	{
		const uint64 diff = old_bytes - new_bytes;
		uint64		cur = pg_atomic_read_u64(&b->live_bytes);

		while (!pg_atomic_compare_exchange_u64(&b->live_bytes, &cur, cur > diff ? cur - diff : 0))
			;
		live = cur > diff ? cur - diff : 0;
	}
	total = live + pg_atomic_read_u64(&b->reserved_bytes);
	peak = pg_atomic_read_u64(&b->peak_bytes);
	while (total > peak && !pg_atomic_compare_exchange_u64(&b->peak_bytes, &peak, total))
		;
}

static inline uint64
sift_par_budget_peak(const SiftParMemBudget *b)
{
	return pg_atomic_read_u64((pg_atomic_uint64 *) &b->peak_bytes);
}

#endif							/* SIFT_CORE_PAR_BUDGET_H */
