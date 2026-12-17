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

static inline bool
sift_maint_worker_busy(const SiftMaintShmem *m, int pid)
{
	for (uint32 k = 0; k < m->nclaimed; k++)
		if (m->slot[m->claimed[k]].pid == pid)
			return true;
	return false;
}

static inline int
sift_maint_worker_by_pid(const SiftMaintShmem *m, int pid)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].pid == pid)
			return w;
	return -1;
}

static inline int
sift_maint_collect_wakes(const SiftMaintShmem *m, Oid db, Oid skip, int self_pid, int *wake)
{
	int			n = 0;

	if (db == skip)
		return 0;
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].db == db &&
			m->worker[w].pid != self_pid && !sift_maint_worker_busy(m, m->worker[w].pid))
			wake[n++] = m->worker[w].procno;
	return n;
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

/* True when db has due, eligible P0 fast work waiting and no fast-pool worker is currently serving db. */
static inline bool
sift_maint_pool_needs_fast(const SiftMaintShmem *m, Oid db, TimestampTz now)
{
	if (!sift_maint_has_due_p0(m, db, now))
		return false;
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state != 0 && m->worker[w].pool == SIFT_MPOOL_FAST &&
			(!OidIsValid(db) || m->worker[w].db == db))
			return false;
	return true;
}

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

static inline bool
sift_maint_slot_is_derived_incr(const SiftMaintShmem *m, const SiftMaintSlot *s)
{
	return s->kind == SIFT_MK_DERIVED_REFRESH && !sift_maint_slot_is_derived_rebuild(m, s);
}

/*
 * Idle fast-slot borrowing: when max_workers >= 2 and P0 demand is absent, bounded
 * fast-incremental derived quanta may borrow an idle fast-pool slot so a long-running
 * heavy derived rebuild cannot starve sibling derived indexes.
 */
static inline bool
sift_maint_can_borrow_fast(const SiftMaintShmem *m, int limit, TimestampTz now)
{
	return limit >= 2 && sift_maint_fast_reserve(limit) > 0 &&
		!sift_maint_has_due_p0(m, InvalidOid, now);
}

/* True when due, eligible P0 work is waiting and all worker slots are actively busy. */
static inline bool
sift_maint_p0_starving(const SiftMaintShmem *m, TimestampTz now)
{
	int			maxw = (int) pg_atomic_read_u32(unconstify(pg_atomic_uint32 *, &m->max_workers));

	return maxw > 0 && m->nclaimed >= (uint32) maxw && sift_maint_has_due_p0(m, InvalidOid, now);
}

static inline SiftMaintPool
sift_maint_kick_pool(const SiftMaintShmem *m, SiftPacerTier tier, bool is_derived_incr, int limit, TimestampTz now)
{
	SiftMaintPool pool = sift_maint_pool_of_tier(tier);
	bool		heavy_blocked = !sift_maint_pool_has_slot(m, limit, SIFT_MPOOL_HEAVY) ||
		(tier > SIFT_TIER_P1 && limit >= 2 && sift_maint_workers_taken(m) >= limit - 1);

	if (pool == SIFT_MPOOL_HEAVY && is_derived_incr && heavy_blocked &&
		sift_maint_can_borrow_fast(m, limit, now) &&
		sift_maint_pool_has_slot(m, limit, SIFT_MPOOL_FAST))
		return SIFT_MPOOL_FAST;
	return pool;
}

static inline SiftMaintPool
sift_maint_pool_for_slot(const SiftMaintShmem *m, const SiftMaintSlot *s, int limit, TimestampTz now)
{
	return sift_maint_kick_pool(m, (SiftPacerTier) s->tier, sift_maint_slot_is_derived_incr(m, s), limit, now);
}

typedef struct SiftDerivedCap
{
	int			rebuild_avail;
	int			incr_avail;
} SiftDerivedCap;

static inline void
sift_maint_derived_cap(const SiftMaintShmem *m, int rebuild_claimed, int incr_claimed, TimestampTz now, SiftDerivedCap *dcap)
{
	int			maxw = (int) pg_atomic_read_u32(unconstify(pg_atomic_uint32 *, &m->max_workers));
	int			base_avail;
	int			borrow = 0;

	if (sift_max_derived_workers <= 0)
	{
		dcap->rebuild_avail = 0;
		dcap->incr_avail = 0;
		return;
	}
	base_avail = sift_max_derived_workers - (rebuild_claimed + incr_claimed);
	dcap->rebuild_avail = Min(sift_max_derived_workers - rebuild_claimed, base_avail);
	if (sift_maint_can_borrow_fast(m, maxw, now))
	{
		int			reserve = sift_maint_fast_reserve(maxw);

		if (incr_claimed < reserve)
			borrow = reserve - incr_claimed;
	}
	dcap->incr_avail = Max(base_avail, 0) + borrow;
}

static inline void
sift_maint_note_derived_claim(SiftMaintShmem *m, const SiftMaintSlot *s)
{
	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return;
	m->derived_incr_streak = sift_maint_slot_is_derived_rebuild(m, s) ? 0 :
		Min(m->derived_incr_streak + 1, (uint32) SIFT_MAINT_DERIVED_WRR_WEIGHT);
}

static inline void
sift_maint_note_derived_step(SiftMaintShmem *m, SiftMaintSlot *s, SiftMaintStep result)
{
	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return;
	if (result == SIFT_MSTEP_MORE)
	{
		if (s->quanta < UINT8_MAX)
			s->quanta++;
		if (s->tier == SIFT_TIER_P2)
			s->score = sift_maint_score(SIFT_TIER_P2, 0);
		m->derived_incr_streak = 0;
	}
	else if (result == SIFT_MSTEP_DONE)
		s->quanta = 0;
}

#endif							/* SIFT_MAINT_POOL_H */
