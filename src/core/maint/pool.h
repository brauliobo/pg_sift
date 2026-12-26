/*
 * core/maint/pool.h - Multi-pool worker partitioning (Fast P0 drain pool vs Heavy compaction/scope pool),
 * dynamic worker scaling, and preemptive fast-pool reservation helpers shared by sched.c, sched_pg.c,
 * and standalone unit tests.
 */
#ifndef SIFT_MAINT_POOL_H
#define SIFT_MAINT_POOL_H

#include "core/maint/sched.h"
#include "datatype/timestamp.h"

typedef enum SiftMaintPool
{
	SIFT_MPOOL_FAST = 0,		/* P0 latency-critical: L0 slab flush, pend_del fold, quarantine mark */
	SIFT_MPOOL_HEAVY = 1		/* P1..P3 heavy: compactions, scope refreshes, BM25 merges, space passes */
} SiftMaintPool;

/* Reserved fast-pool slots when >= 2 total maintenance workers are configured. */

static inline int
sift_maint_worker_by_pid(const SiftMaintShmem *m, int pid)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].pid == pid)
			return w;
	return -1;
}

/*
 * Pool-aware slot admission:
 *   - Heavy jobs cannot consume the fast pool's reserved slots (heavy < limit - fast_reserve).
 *   - Fast jobs may use their reserved slots and overflow into any idle heavy slots (total < limit).
 */

/* True when db has due, eligible P0 fast work waiting and no fast-pool worker is currently serving db. */

/*
 * Derived refresh work classes:
 *   - Heavy rebuild: multi-quantum continuation (quanta > 0), active scope rebuild phase,
 *     multi-part rebuild (total > 1), or a step that has already written >= SIFT_MAINT_DERIVED_INCR_BYTES.
 *   - Fast incremental: bounded single-quantum delta refresh (quanta == 0 and not in heavy rebuild).
 */
static inline bool
sift_maint_slot_is_derived_rebuild(const SiftMaintShmem *m, const SiftMaintSlot *s)
{
	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return false;
	if (s->quanta > 0)
		return true;
	if (s->state != SIFT_SLOT_CLAIMED)
		return false;
	{
		const SiftMaintLive *lv = &m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS];

		return s->phase == SIFT_PHASE_SCOPE_REFRESH || s->total > 1 || lv->total > 1 ||
			s->bytes_written + lv->bytes_written >= SIFT_MAINT_DERIVED_INCR_BYTES;
	}
}

#endif							/* SIFT_MAINT_POOL_H */
