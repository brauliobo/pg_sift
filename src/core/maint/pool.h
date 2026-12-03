/*
 * core/maint/pool.h - Multi-pool worker partitioning (Fast P0 drain pool vs Heavy compaction/scope pool),
 * dynamic worker scaling, and preemptive fast-pool reservation helpers shared by sched.c, sched_pg.c,
 * and standalone unit tests.
 */
#ifndef SIFT_MAINT_POOL_H
#define SIFT_MAINT_POOL_H

#include "core/maint/sched.h"

typedef enum SiftMaintPool
{
	SIFT_MPOOL_FAST = 0,		/* P0 latency-critical: L0 slab flush, pend_del fold, quarantine mark */
	SIFT_MPOOL_HEAVY = 1		/* P1..P3 heavy: compactions, scope refreshes, BM25 merges, space passes */
} SiftMaintPool;

static inline SiftMaintPool
sift_maint_pool_of_tier(SiftPacerTier tier)
{
	return tier == SIFT_TIER_P0 ? SIFT_MPOOL_FAST : SIFT_MPOOL_HEAVY;
}

/* Reserved fast-pool slots when >= 2 total maintenance workers are configured. */
static inline int
sift_maint_fast_reserve(int limit)
{
	return limit >= 2 ? Max(1, limit / 3) : 0;
}

static inline void
sift_maint_pool_counts(const SiftMaintShmem *m, int *fast_out, int *heavy_out)
{
	int			fast = 0,
				heavy = 0;

	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
	{
		if (m->worker[w].state == 0)
			continue;
		if (m->worker[w].pool == SIFT_MPOOL_FAST)
			fast++;
		else
			heavy++;
	}
	*fast_out = fast;
	*heavy_out = heavy;
}

static inline int
sift_maint_workers_taken(const SiftMaintShmem *m)
{
	int			fast,
				heavy;

	sift_maint_pool_counts(m, &fast, &heavy);
	return fast + heavy;
}

/*
 * Pool-aware slot admission:
 *   - Heavy jobs cannot consume the fast pool's reserved slots (heavy < limit - fast_reserve).
 *   - Fast jobs may use their reserved slots and overflow into any idle heavy slots (total < limit).
 */
static inline bool
sift_maint_pool_has_slot(const SiftMaintShmem *m, int limit, SiftMaintPool pool)
{
	int			fast,
				heavy,
				reserve;

	if (limit <= 0)
		return false;
	sift_maint_pool_counts(m, &fast, &heavy);
	if (fast + heavy >= limit)
		return false;
	if (pool == SIFT_MPOOL_FAST)
		return true;
	reserve = sift_maint_fast_reserve(limit);
	return heavy < limit - reserve;
}

/* True when db has P0 fast work waiting and no fast-pool worker is currently serving db. */
static inline bool
sift_maint_pool_needs_fast(const SiftMaintShmem *m, Oid db)
{
	if (m->queued_tier[SIFT_TIER_P0] == 0)
		return false;
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state != 0 && m->worker[w].pool == SIFT_MPOOL_FAST &&
			(!OidIsValid(db) || m->worker[w].db == db))
			return false;
	return true;
}

#endif							/* SIFT_MAINT_POOL_H */
