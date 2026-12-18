/*
 * core/maint/sched_reap.c - what keeps the queue of sched.h honest while nobody is looking: the claims and worker slots of processes that are gone, the heat of the relations that fades, and
 * the test that says the table has nothing in it for a launcher to look at.
 */
#include "core/maint/pool.h"
#include "core/maint/sched.h"

#include "datatype/timestamp.h"

bool
sift_maint_worker_starts_blocked(SiftMaintShmem *m)
{
	if (pg_atomic_read_u32(&m->incompatible) == 0)
		return false;
	sift_maint_begin(m);
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 1)
			sift_maint_worker_free(m, w);
	sift_maint_end(m);
	return true;
}

void
sift_maint_worker_free(SiftMaintShmem *m, int w)
{
	m->worker[w] = (SiftMaintWorkerSlot) {.gen = m->worker[w].gen};
	pg_atomic_fetch_sub_u32(&m->active_workers, 1);
}

bool
sift_maint_worker_started(SiftMaintShmem *m, SiftMaintTicket t, Oid db, int pid, int procno)
{
	SiftMaintWorkerSlot *ws = &m->worker[t.worker];
	int			maxw = (int) pg_atomic_read_u32(&m->max_workers);
	bool		ok;

	sift_maint_begin(m);
	ok = !pg_atomic_read_u32(&m->incompatible) && ws->gen == t.gen && ws->state != 2;
	if (ok && sift_maint_workers_taken(m) + (ws->state == 0 ? 1 : 0) > maxw)
	{
		if (ws->state == 1)
			sift_maint_worker_free(m, t.worker);
		ok = false;
	}
	if (ok && ws->state == 0)
		pg_atomic_fetch_add_u32(&m->active_workers, 1);
	if (ok)
		*ws = (SiftMaintWorkerSlot) {.state = 2, .pool = t.pool, .gen = t.gen, .pid = pid, .procno = procno, .db = db};
	sift_maint_end(m);
	return ok;
}

static bool
has_earlier_db_worker_locked(const SiftMaintShmem *m, int worker, Oid db)
{
	for (int j = 0; j < worker; j++)
		if (m->worker[j].state != 0 && m->worker[j].db == db)
			return true;
	return false;
}

bool
sift_maint_worker_has_earlier(SiftMaintShmem *m, int worker, Oid db)
{
	bool		earlier;

	if (worker <= 0 || !OidIsValid(db))
		return false;
	sift_shm_lock(&m->lock);
	earlier = has_earlier_db_worker_locked(m, worker, db);
	sift_shm_unlock(&m->lock);
	return earlier;
}

bool
sift_maint_worker_retire_throttled(SiftMaintShmem *m, int worker, int pid)
{
	SiftMaintWorkerSlot *ws = &m->worker[worker];
	bool		retire = false;

	if (worker <= 0)
		return false;
	sift_maint_begin(m);
	if (ws->state == 2 && ws->pid == pid && has_earlier_db_worker_locked(m, worker, ws->db))
	{
		sift_maint_worker_free(m, worker);
		retire = true;
	}
	sift_maint_end(m);
	return retire;
}

bool
sift_maint_worker_retire_excess(SiftMaintShmem *m, int worker, int pid)
{
	SiftMaintWorkerSlot *ws = &m->worker[worker];
	int			maxw = (int) pg_atomic_read_u32(&m->max_workers);
	bool		retire = false;

	sift_maint_begin(m);
	if (ws->state == 2 && ws->pid == pid && sift_maint_workers_taken(m) > maxw)
	{
		sift_maint_worker_free(m, worker);
		retire = true;
	}
	sift_maint_end(m);
	return retire;
}

void
sift_maint_worker_exit(SiftMaintShmem *m, int worker, int pid)
{
	SiftMaintWorkerSlot *ws = &m->worker[worker];

	sift_maint_begin(m);
	if (ws->state == 2 && ws->pid == pid)
	{
		for (int at = (int) m->nclaimed - 1; at >= 0; at--)
		{
			SiftMaintSlot *s = &m->slot[m->claimed[at]];

			if (s->pid == pid)
			{
				sift_maint_unclaim(m, s);
				sift_maint_requeue(m, s, 0);
				m->stats.reclaimed++;
				sift_maint_tally_end(m, (int) (s - m->slot), SIFT_MAINT_REAPED, 0);
			}
		}
		sift_maint_worker_free(m, worker);
	}
	sift_maint_end(m);
}

void
sift_maint_worker_unconnected(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket t, Oid db, SiftMaintUnconnected why)
{
	if (why == SIFT_UNCONNECTED_DB_GONE)
		sift_maint_db_purge(m, db);
	else if (why == SIFT_UNCONNECTED_FAILED)
		sift_maint_db_connect_failed(m, host->now(), db);
	sift_maint_begin(m);
	if (m->worker[t.worker].state == 1 && m->worker[t.worker].gen == t.gen)
		sift_maint_worker_free(m, t.worker);
	sift_maint_end(m);
	sift_maint_dispatch(m, host, SIFT_MAINT_MODE_DYNAMIC, why == SIFT_UNCONNECTED_TERMINATED ? db : InvalidOid);
}

uint64
sift_maint_request_seq(SiftMaintShmem *m)
{
	uint64		seq;

	sift_shm_lock_shared(&m->lock);
	seq = m->req_seq;
	sift_shm_unlock(&m->lock);
	return seq;
}

/* The claim of a pid that will not complete it goes back to the queue; a failed step backs off, as an error of the step does */
static int
release_pid_locked(SiftMaintShmem *m, const SiftMaintHost *host, int pid, bool failed)
{
	TimestampTz now = host->now();
	int			n = 0;

	for (int at = (int) m->nclaimed - 1; at >= 0; at--)
	{
		SiftMaintSlot *s = &m->slot[m->claimed[at]];

		if (s->pid != pid)
			continue;
		sift_maint_unclaim(m, s);
		if (failed)
		{
			s->failures++;
			s->crashes++;
			s->last_skip = SIFT_SKIP_ERROR;
		}
		sift_maint_requeue(m, s, failed ? now + sift_maint_kind_backoff_us(m, (SiftMaintKind) s->kind, s->failures) : 0);
		m->stats.reclaimed++;
		sift_maint_tally_end(m, (int) (s - m->slot), SIFT_MAINT_REAPED, 0);
		n++;
	}
	return n;
}

int
sift_maint_release_pid(SiftMaintShmem *m, const SiftMaintHost *host, int pid, bool failed)
{
	int			n;
	int			wakes[SIFT_MAINT_REL_HOLDS];
	int			nwake = 0;

	sift_maint_begin(m);
	n = release_pid_locked(m, host, pid, failed);
	if (n > 0)
		nwake = sift_maint_rel_hold_wakes(m, InvalidOid, InvalidOid, wakes);
	sift_maint_end(m);
	if (host->wake != NULL)
		for (int k = 0; k < nwake; k++)
			host->wake(wakes[k]);
	return n;
}

typedef struct Pids
{
	int			n;
	int		   *pid;
} Pids;

static Pids
pids_new(void)
{
	return (Pids) {.pid = palloc((SIFT_MAINT_SLOTS + SIFT_MAINT_MAX_WORKERS + SIFT_MAINT_REL_HOLDS) * sizeof(int))};
}

static int
pid_order(const void *a, const void *b)
{
	return (*(const int *) a > *(const int *) b) - (*(const int *) a < *(const int *) b);
}

static bool
pids_has(const Pids *p, int pid)
{
	if (p->n <= 4)
	{
		for (int k = 0; k < p->n; k++)
			if (p->pid[k] == pid)
				return true;
		return false;
	}
	return bsearch(&pid, p->pid, p->n, sizeof(int), pid_order) != NULL;
}

/* What the reaper read under the lock: a worker slot that was not running then (gen -1), or one started again since (another gen), is never taken for a pid found gone */
typedef struct Owners
{
	uint32		gen_seen;
	bool		lapsed;
	int32		worker_gen[SIFT_MAINT_MAX_WORKERS];
} Owners;

/* The distinct pids that run a worker or own a claim, sorted; lapsed says a worker that never started has overstayed its lease */
static void
owner_pids(SiftMaintShmem *m, TimestampTz now, Pids *p, Owners *o)
{
	int			n = 0;

	o->lapsed = false;
	sift_shm_lock(&m->lock);
	o->gen_seen = m->next_gen;
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
	{
		bool		running = m->worker[w].state == 2;

		o->lapsed |= m->worker[w].state == 1 && m->worker[w].lease_until < now;
		o->worker_gen[w] = running ? m->worker[w].gen : -1;
		if (running)
			p->pid[n++] = m->worker[w].pid;
	}
	for (uint32 at = 0; at < m->nclaimed; at++)
		p->pid[n++] = m->slot[m->claimed[at]].pid;
	if (m->rel_holds_active > 0)
		for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
			if (m->rel_holds[i].count > 0)
				p->pid[n++] = m->rel_holds[i].pid;
	sift_shm_unlock(&m->lock);
	qsort(p->pid, n, sizeof(int), pid_order);
	p->n = 0;
	for (int k = 0; k < n; k++)
		if (p->n == 0 || p->pid[p->n - 1] != p->pid[k])
			p->pid[p->n++] = p->pid[k];
}

static int
reap_dead(SiftMaintShmem *m, const SiftMaintHost *host, TimestampTz now, const Pids *dead, const Owners *o)
{
	int			n = 0;
	int			wakes[SIFT_MAINT_REL_HOLDS];
	int			nwake = 0;

	sift_maint_begin(m);
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
	{
		SiftMaintWorkerSlot *ws = &m->worker[w];

		if (ws->state == 1 && ws->lease_until < now)
		{
			sift_maint_worker_free(m, w);
			m->stats.lease_lapsed++;
		}
		else if (ws->state == 2 && ws->gen == o->worker_gen[w] && pids_has(dead, ws->pid))
			sift_maint_worker_free(m, w);
	}
	if (m->rel_holds_active > 0)
		for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
		{
			SiftMaintRelHold *h = &m->rel_holds[i];

			if (h->count > 0 && pids_has(dead, h->pid))
			{
				memset(h, 0, sizeof(*h));
				m->rel_holds_active--;
			}
		}
	for (int at = (int) m->nclaimed - 1; at >= 0; at--)
	{
		SiftMaintSlot *s = &m->slot[m->claimed[at]];

		if (s->gen <= o->gen_seen && pids_has(dead, s->pid))
		{
			sift_maint_unclaim(m, s);
			s->failures++;
			s->crashes++;
			s->last_skip = SIFT_SKIP_ERROR;
			sift_maint_requeue(m, s, now + sift_maint_kind_backoff_us(m, (SiftMaintKind) s->kind, s->failures));
			m->stats.reclaimed++;
			sift_maint_tally_end(m, (int) (s - m->slot), SIFT_MAINT_REAPED, 0);
			n++;
		}
	}
	if (n > 0)
		nwake = sift_maint_rel_hold_wakes(m, InvalidOid, InvalidOid, wakes);
	sift_maint_end(m);
	if (host->wake != NULL)
		for (int k = 0; k < nwake; k++)
			host->wake(wakes[k]);
	return n;
}

/*
 * Liveness is asked once for each distinct pid and outside the lock (the host may take locks of its own); what is given back is then taken in one pass over the table. A claim made after
 * the owners were read (a generation past gen_seen) is never taken for the claim of a pid that is gone, nor a worker started since on a slot: the number may be a new process's.
 */
int
sift_maint_reap(SiftMaintShmem *m, const SiftMaintHost *host)
{
	TimestampTz now = host->now();
	Pids		owners;
	Pids		dead;
	Owners		o;
	int			n = 0;

	if (sift_maint_idle(m) && m->rel_holds_active == 0)
		return 0;
	owners = pids_new();
	dead = pids_new();
	owner_pids(m, now, &owners, &o);
	for (int k = 0; k < owners.n; k++)
		if (!host->pid_alive(owners.pid[k]))
			dead.pid[dead.n++] = owners.pid[k];
	if (dead.n > 0 || o.lapsed)
		n = reap_dead(m, host, now, &dead, &o);
	pfree(owners.pid);
	pfree(dead.pid);
	return n;
}

void
sift_maint_reap_due(SiftMaintShmem *m, const SiftMaintHost *host, TimestampTz now)
{
	uint64 last = pg_atomic_read_u64(&m->last_reap_us);

	if ((last == 0 || now - (TimestampTz) last >= SIFT_MAINT_YIELD_CHECK_US) &&
		pg_atomic_compare_exchange_u64(&m->last_reap_us, &last, (uint64) now))
		(void) sift_maint_reap(m, host);
}

void
sift_maint_heat_note(SiftMaintShmem *m, Oid rel)
{
	SIFT_SHM_BACKEND_LOCAL uint32 reads;

	if ((++reads & 127) == 0)
		pg_atomic_fetch_add_u32(&m->heat[sift_fmix32(rel) % SIFT_MAINT_HEAT], 1);
}

uint32
sift_maint_heat(SiftMaintShmem *m, Oid rel)
{
	return pg_atomic_read_u32(&m->heat[sift_fmix32(rel) % SIFT_MAINT_HEAT]);
}

void
sift_maint_heat_decay_due(SiftMaintShmem *m, TimestampTz now)
{
	uint64		at = pg_atomic_read_u64(&m->heat_decayed_us);
	uint64		naps = (uint64) (now - (TimestampTz) at) / ((uint64) Max(m->naptime_ms, 1) * 1000);

	if (naps == 0 || !pg_atomic_compare_exchange_u64(&m->heat_decayed_us, &at, (uint64) now))
		return;
	for (int i = 0; i < SIFT_MAINT_HEAT; i++)
		pg_atomic_write_u32(&m->heat[i], pg_atomic_read_u32(&m->heat[i]) >> Min(naps, 31));
}

bool
sift_maint_idle(SiftMaintShmem *m)
{
	return m->nqueued == 0 && m->nclaimed == 0 && pg_atomic_read_u32(&m->active_workers) == 0 && !m->rescan_needed;
}
