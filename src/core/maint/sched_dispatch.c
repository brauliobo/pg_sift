#include "core/maint/sched_pick.h"
#include "datatype/timestamp.h"

/* In dynamic mode workers own the wake for deferred requests. */
static SiftMaintKick
kick_deferred(SiftMaintShmem *m, const SiftMaintHost *host, Oid skip, SiftMaintKick kick)
{
	TimestampTz now = host->now();
	SiftMaintDeferDbs defer = {.skip = skip,.ready_by = PG_INT64_MAX};
	SiftPacerTier tier;
	Oid db;
	int i;
	SiftMaintTicket t;

	sift_shm_lock_shared(&m->lock);
	i = kick == SIFT_KICK_DEFERRED || m->ndelay > 0 ? sift_maint_pick(m, InvalidOid, true, false, now, PICK_UNSERVED, &defer) : -1;
	if (i < 0)
	{
		sift_shm_unlock(&m->lock);
		return SIFT_KICK_NONE;
	}
	db = m->slot[i].db;
	tier = (SiftPacerTier) m->slot[i].tier;
	sift_shm_unlock(&m->lock);
	t = sift_maint_worker_reserve(m, host, db, tier);
	return t.worker >= 0 && sift_maint_spawn_reserved(m, host, db, t) ? SIFT_KICK_SPAWNED : SIFT_KICK_NOSLOT;
}

static SiftMaintKick
dispatch_one(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, Oid skip)
{
	SiftMaintKick kick = sift_maint_kick_but(m, host, skip);

	if (mode == SIFT_MAINT_MODE_DYNAMIC && (kick == SIFT_KICK_WOKE || kick == SIFT_KICK_NOSLOT))
	{
		uint32		before = pg_atomic_read_u32(&m->active_workers);

		/* Without a launcher, a recent reap throttle cannot leave dead worker slots blocking the only dispatch. */
		if (before > 0)
		{
			(void) sift_maint_reap(m, host);
			if (pg_atomic_read_u32(&m->active_workers) < before)
				kick = sift_maint_kick_but(m, host, skip);
		}
	}
	if (mode == SIFT_MAINT_MODE_DYNAMIC && (kick == SIFT_KICK_DEFERRED || kick == SIFT_KICK_NONE))
		kick = kick_deferred(m, host, skip, kick);
	return kick;
}

bool
sift_maint_worker_handoff(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket *ticket, Oid db, int pid, int procno, bool yielded)
{
	bool		due;

	sift_maint_begin(m);
	due = sift_maint_due_soon_idx(m, db, PG_INT64_MAX);
	if (due && !yielded)
	{
		sift_maint_end(m);
		return false;
	}
	sift_maint_worker_free(m, ticket->worker);
	sift_maint_end(m);
	if (!due)
		return true;
	if (dispatch_one(m, host, SIFT_MAINT_MODE_DYNAMIC, db) == SIFT_KICK_SPAWNED)
		return true;
	sift_maint_begin(m);
	if (m->worker[ticket->worker].state == 0)
	{
		SiftMaintWorkerSlot *ws = &m->worker[ticket->worker];

		*ws = (SiftMaintWorkerSlot) {.state = 2,.pool = ticket->pool,.gen = ws->gen + 1,.pid = pid,.procno = procno,.db = db};
		ticket->gen = ws->gen;
		pg_atomic_fetch_add_u32(&m->active_workers, 1);
		sift_maint_end(m);
		return false;
	}
	sift_maint_end(m);
	return true;
}

void
sift_maint_dispatch(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, Oid skip)
{
	uint32 launcher = mode == SIFT_MAINT_MODE_LAUNCHER ? pg_atomic_read_u32(&m->launcher) : 0;

	if (launcher != 0)
	{
		host->wake((int) launcher - 1);
		return;
	}
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (dispatch_one(m, host, mode, skip) != SIFT_KICK_SPAWNED)
			break;
}
