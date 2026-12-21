/*
 * core/maint/sched_kick.c - worker reservation, spawning, and kick
 * scheduling split from core/maint/sched.c.
 */
#include "core/maint/pool.h"
#include "core/maint/sched_pick.h"
#include "datatype/timestamp.h"
#include "port/pg_bitutils.h"
#include "core/hash.h"
#include "core/u64set.h"
#include "core/maint/sched_internal.h"

static void ticket_free_locked(SiftMaintShmem *m, SiftMaintTicket t) { if (m->worker[t.worker].state == 1 && m->worker[t.worker].gen == t.gen) sift_maint_worker_free(m, t.worker); }

static SiftMaintTicket
reserve_locked(SiftMaintShmem *m, Oid db, SiftPacerTier tier, TimestampTz now, int effective_max, SiftMaintPool pool)
{
	int			limit = Min(effective_max, (int) pg_atomic_read_u32(&m->max_workers));

	if (pg_atomic_read_u32(&m->incompatible) || !sift_maint_pool_has_slot(m, limit, pool) ||
		(pool == SIFT_MPOOL_HEAVY && tier > SIFT_TIER_P1 && limit >= 2 && sift_maint_workers_taken(m) >= limit - 1))
		return (SiftMaintTicket) {-1};
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
	{
		if (m->worker[w].state != 0)
			continue;
		m->worker[w] = (SiftMaintWorkerSlot) {.state = 1, .pool = (uint8) pool, .gen = m->worker[w].gen + 1, .db = db, .lease_until = now + SIFT_MAINT_LEASE_US};
		pg_atomic_fetch_add_u32(&m->active_workers, 1);
		return (SiftMaintTicket) {w, m->worker[w].gen, (uint8) pool};
	}
	return (SiftMaintTicket) {-1};
}

/*
 * The workers of the other pool count against the same sift.max_maint_workers. Each pool takes its slot and then reads the count of the other, so of two that take theirs together at least
 * one sees both and gives its own back: the limit is never passed, even for a moment. The caller holds no lock of the table
 */
static bool
reserve_over_shared_limit(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket t)
{
	bool		over = (int) pg_atomic_read_u32(&m->active_workers) + (host->other_workers != NULL ? host->other_workers() : 0) > (int) pg_atomic_read_u32(&m->max_workers);

	if (over)
	{
		sift_maint_begin(m);
		ticket_free_locked(m, t);
		sift_maint_end(m);
	}
	return over;
}

static int effective_max_of(SiftMaintShmem *m, const SiftMaintHost *host) { return host->effective_max != NULL ? host->effective_max(m) : (int) pg_atomic_read_u32(&m->max_workers); }

SiftMaintTicket
sift_maint_worker_reserve(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftPacerTier tier)
{
	TimestampTz now = host->now();
	int			cap = effective_max_of(m, host);
	SiftMaintTicket t;

	sift_maint_begin(m);
	t = reserve_locked(m, db, tier, now, cap, sift_maint_pool_of_tier(tier));
	sift_maint_end(m);
	return t.worker >= 0 && reserve_over_shared_limit(m, host, t) ? (SiftMaintTicket) {-1} : t;
}

bool
sift_maint_spawn_reserved(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftMaintTicket t)
{
	bool		ok = host->spawn(db, t);

	sift_maint_begin(m);
	if (!ok)
		ticket_free_locked(m, t);
	m->stats.spawned += ok;
	m->stats.spawn_failed += !ok;
	sift_maint_end(m);
	return ok;
}

SiftMaintKick sift_maint_kick(SiftMaintShmem *m, const SiftMaintHost *host) { return sift_maint_kick_but(m, host, InvalidOid); }

SiftMaintKick
sift_maint_kick_but(SiftMaintShmem *m, const SiftMaintHost *host, Oid skip)
{
	TimestampTz now = host->now();
	SiftMaintDeferDbs defer = {.skip = skip};
	bool		busy = false, rescan = false, lower_claimed = false, chosen_incr = false;
	SiftPacerTier tier = SIFT_TIER_P0;
	SiftMaintKick res = SIFT_KICK_WOKE;
	Oid			db = InvalidOid, p0_blocked;
	SiftMaintTicket t = {-1};
	int			i, j = -1, cap, self_pid = host->self_pid(), nwake = 0, wake[SIFT_MAINT_MAX_WORKERS];
#ifdef SIFT_TESTING
	int			self_w = -1;
#endif

	if (sift_maint_worker_starts_blocked(m))
		return SIFT_KICK_NONE;
	sift_maint_reap_due(m, host, now);
	sift_shm_lock_shared(&m->lock);
	i = sift_maint_pick_paced(m, host, InvalidOid, true, now, PICK_BEST, true, true, &defer, false);
	p0_blocked = sift_maint_p0_blocked_by_lower(m, now);
	if (i < 0)
	{
		if (m->rescan_needed && m->nrefused == 0 && m->nqueued + m->nclaimed < SIFT_MAINT_COALESCE_OCCUPANCY &&
			OidIsValid(db = sift_maint_db_rescan_next(m, now, skip)))
		{
			tier = SIFT_TIER_P3;
			rescan = true;
		}
		else
		{
			res = defer.n > 0 ? SIFT_KICK_DEFERRED : SIFT_KICK_NONE;
			sift_shm_unlock(&m->lock);
			if (OidIsValid(p0_blocked))
				host->note_starved(SIFT_TIER_P0, p0_blocked, now);
			return res;
		}
	}
#ifdef SIFT_TESTING
	self_w = sift_maint_worker_by_pid(m, self_pid);
#endif
	if (!rescan)
		nwake = sift_maint_collect_wakes(m, m->slot[i].db, skip, self_pid, wake);
	if (!rescan)
	{
		Oid			best_db = m->slot[i].db;
		SiftPacerTier best_tier = (SiftPacerTier) m->slot[i].tier;
		int			mw = (int) pg_atomic_read_u32(&m->max_workers);
		bool		unserved_cold = mw < 2 || sift_maint_workers_taken(m) + 1 < mw;
		bool		turn = (m->spawn_seq + 1) % SIFT_MAINT_FAIR_EVERY == 0 &&
			(j = sift_maint_pick_paced(m, host, best_db, true, now, PICK_STARVED, true, true, &defer, false)) >= 0;

		int			chosen = -1;

		if (!turn)
			j = sift_maint_pick_paced(m, host, InvalidOid, unserved_cold, now, PICK_UNSERVED, true, true, &defer, false);
		if (j >= 0 && (turn || best_tier > SIFT_TIER_P0 || m->slot[j].tier == SIFT_TIER_P0))
			chosen = j;
		else if (best_db != skip && sift_maint_needs_worker(m, best_db, !sift_maint_defer_has(&defer, best_db), now))
		{
			j = 0; busy = true; chosen = i;
		}
		else if (j >= 0)
			chosen = j;
		else if (best_tier == SIFT_TIER_P0 && sift_maint_has_lower_claim(m, SIFT_TIER_P0))
			p0_blocked = best_db;
		if (chosen >= 0)
		{
			db = m->slot[chosen].db; tier = (SiftPacerTier) m->slot[chosen].tier;
			chosen_incr = sift_maint_slot_is_derived_incr(m, &m->slot[chosen]);
		}
		if ((chosen < 0 || (tier > SIFT_TIER_P0 && !chosen_incr)) &&
			!sift_maint_pool_has_slot(m, mw, SIFT_MPOOL_HEAVY) &&
			sift_maint_can_borrow_fast(m, mw, now) &&
			sift_maint_pool_has_slot(m, mw, SIFT_MPOOL_FAST))
		{
			int			di = sift_maint_pick_derived_incr(m, now, &defer);

			if (di >= 0 && (sift_maint_worker_for(m, m->slot[di].db) < 0 ||
							sift_maint_needs_worker(m, m->slot[di].db, !sift_maint_defer_has(&defer, m->slot[di].db), now)))
			{
				chosen = di;
				j = di;
				db = m->slot[di].db;
				tier = (SiftPacerTier) m->slot[di].tier;
				chosen_incr = true;
				busy = sift_maint_worker_for(m, db) >= 0;
			}
		}
	}
	bool		has_worker = busy || (!rescan && j >= 0 && sift_maint_worker_for(m, db) >= 0);

	sift_shm_unlock(&m->lock);
	if (rescan || j >= 0)
	{
		bool		db_deferred = !rescan && (sift_maint_defer_has(&defer, db) || (has_worker && host->defer_cold != NULL && host->defer_cold(db)));

		cap = effective_max_of(m, host);
		sift_maint_begin(m);
		lower_claimed = sift_maint_has_lower_claim(m, tier);
		if (rescan)
			res = (!m->rescan_needed || sift_maint_worker_for(m, db) >= 0) ? SIFT_KICK_NONE : (t = reserve_locked(m, db, tier, now, cap, SIFT_MPOOL_HEAVY)).worker >= 0 ? SIFT_KICK_SPAWNED : SIFT_KICK_NOSLOT;
		else
		{
			SiftMaintPool pool = sift_maint_kick_pool(m, tier, chosen_incr, cap, now);
			bool		need = sift_maint_needs_worker(m, db, !db_deferred, now) ||
				(pool == SIFT_MPOOL_FAST && tier == SIFT_TIER_P0 && !db_deferred && sift_maint_pool_needs_fast(m, db, now));

			res = !need ? SIFT_KICK_WOKE : (t = reserve_locked(m, db, tier, now, cap, pool)).worker >= 0 ? SIFT_KICK_SPAWNED : SIFT_KICK_NOSLOT;
		}
		m->spawn_seq += res == SIFT_KICK_SPAWNED;
		sift_maint_end(m);
	}
	if (res == SIFT_KICK_SPAWNED && reserve_over_shared_limit(m, host, t))
		res = SIFT_KICK_NOSLOT;
	for (int w = 0; w < nwake; w++)
	{
#ifdef SIFT_TESTING
		if (self_w >= 0)
			pg_atomic_fetch_add_u64(wake[w] == m->worker[self_w].procno ? &m->test_watch.self_wakes : &m->test_watch.peer_wakes, 1);
#endif
		host->wake(wake[w]);
	}
	if (OidIsValid(p0_blocked))
		host->note_starved(SIFT_TIER_P0, p0_blocked, now);
	if (res == SIFT_KICK_NOSLOT)
	{
		if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
			host->note_starved(tier, db, now);
		return busy ? SIFT_KICK_WOKE : SIFT_KICK_NOSLOT;
	}
	if (res != SIFT_KICK_SPAWNED || sift_maint_spawn_reserved(m, host, db, t))
		return res;
	if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
		host->note_starved(tier, db, now);
	return busy ? SIFT_KICK_WOKE : SIFT_KICK_NOSLOT;
}

SiftMaintEnq
sift_maint_request(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, const SiftMaintReq *req)
{
	SiftMaintEnq res = sift_maint_enqueue(m, host, req);

	if (mode >= SIFT_MAINT_MODE_DYNAMIC && res != SIFT_ENQ_UNAVAILABLE &&
		(mode == SIFT_MAINT_MODE_DYNAMIC || res != SIFT_ENQ_COALESCED))
		sift_maint_dispatch(m, host, mode, InvalidOid);
	return res;
}
