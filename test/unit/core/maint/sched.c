/*
 * test/unit/core/maint/sched.c - the queue of core/maint/sched.c on a fake host: one busy database gets as many workers as it has runnable requests (up to the cap), a request that
 * coalesces into a stranded one (no worker is there for it) still starts one, a request put back for a busy lock keeps the worker of its database, and the queue holds a request for every
 * partition of a large server. A worker that starts after its lease lapsed runs for its database on a slot no one took again, and never takes or gives back the slot reserved for another,
 * nor does a kick or a reservation over the shared limit whose slot was reaped meanwhile. A worker that starts on the pid of one that died while the reaper asked is never reaped. A lookup
 * without the lock never reads the queue at a key removed while it probes. A request of a relation a worker steps waits for that step instead of coming back busy.
 */
#define SIFT_SHM_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/maint/sched.c"
#include "core/maint/sched_pick.c"
#include "core/maint/jobs.c"
#include "core/maint/db.c"
#include "core/maint/sched_reap.c"

sem_t		sift_shm_sems[SIFT_SHM_MAX_PROCS];
__thread int sift_shm_procno;
__thread sigjmp_buf *sift_shm_jmp;

static TimestampTz clock_now = 1000000;
static int	spawns;
static int	starved;
static uint32 woken;
static bool spawn_ok = true;
static SiftMaintTicket spawned;
static SiftMaintShmem *m;

void
sift_horizon_ring_init(SiftStandbyHorizon *r)
{
	memset(r, 0, sizeof(*r));
}

void
sift_shm_wake(int procno)
{
}

void
sift_shm_before_exit(void (*fn) (int, Datum))
{
}

static TimestampTz host_now(void) { return clock_now; }
static int	host_pid(void) { return 4242; }
static bool host_alive(int pid) { return true; }
static bool host_spawn(Oid db, SiftMaintTicket t) { spawns++; spawned = t; return spawn_ok; }
static void host_wake(int procno) { woken |= UINT32_C(1) << (procno % 32); }
static bool host_defer_cold(Oid db) { return false; }
static void host_starved(SiftPacerTier tier, TimestampTz now) { starved++; }
static bool host_yield(SiftPacerTier tier, TimestampTz now) { return false; }
static int	host_bgw(void) { return 0; }

static const SiftMaintHost host = {
	.now = host_now,.self_pid = host_pid,.pid_alive = host_alive,.spawn = host_spawn,.wake = host_wake,.defer_cold = host_defer_cold,
	.note_starved = host_starved,.should_yield = host_yield,.bgworkers_in_use = host_bgw
};

static void
fresh(uint32 max_workers)
{
	free(m);
	SIFT_CHECK(posix_memalign((void **) &m, PG_CACHE_LINE_SIZE, sizeof(SiftMaintShmem)) == 0);
	sift_maint_shmem_init(m, 1, max_workers, 1000);
	spawns = starved = woken = 0;
	spawn_ok = true;
}

static SiftMaintReq
req(Oid db, Oid rel, SiftMaintKind kind)
{
	return (SiftMaintReq) {.db = db,.rel = rel,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT};
}

static SiftMaintEnq
enq(Oid db, Oid rel, SiftMaintKind kind)
{
	SiftMaintReq r = req(db, rel, kind);

	return sift_maint_enqueue(m, &host, &r);
}

static int
kick_all(void)
{
	int			n = 0;

	while (sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED)
		n++;
	return n;
}

/* One database with four tables to flush and sift.max_maint_workers = 4: four workers, not one; two tables: two */
static void
test_busy_db(void)
{
	fresh(4);
	for (Oid rel = 1; rel <= 4; rel++)
		(void) enq(5, rel, SIFT_MK_SLAB_FLUSH);
	SIFT_CHECKF(kick_all() == 4, "a busy database gets a worker for each runnable request up to the cap: %d", spawns);
	fresh(4);
	for (Oid rel = 1; rel <= 2; rel++)
		(void) enq(5, rel, SIFT_MK_SLAB_FLUSH);
	SIFT_CHECKF(kick_all() == 2, "never more workers than runnable requests: %d", spawns);
	fresh(2);
	for (Oid rel = 1; rel <= 4; rel++)
		(void) enq(5, rel, SIFT_MK_SLAB_FLUSH);
	SIFT_CHECKF(kick_all() == 2 && starved == 0, "a served database at the cap starves no tier: %d workers, %d starved", spawns, starved);
}

/* A held database gets no worker, busy or not */
static void
test_held_db(void)
{
	fresh(4);
	for (Oid rel = 1; rel <= 3; rel++)
		(void) enq(6, rel, SIFT_MK_SLAB_FLUSH);
	sift_maint_db_hold(m, 6);
	SIFT_CHECKF(kick_all() == 0 && spawns == 0, "a held database gets no worker: %d", spawns);
	sift_maint_db_release(m, 6);
	SIFT_CHECKF(kick_all() == 3, "its workers start once it is let go: %d", spawns);
}

/* A hold is counted: two statements that copy one template hold it until both end, and a connection or a refused one of the database never lets it go */
static void
test_hold_count(void)
{
	fresh(4);
	sift_maint_db_hold(m, 6);
	sift_maint_db_hold(m, 6);
	sift_maint_db_release(m, 6);
	SIFT_CHECKF(sift_maint_db_held(m, 6, clock_now), "the second hold stands when the first ends");
	sift_maint_db_connected(m, 6);
	SIFT_CHECKF(sift_maint_db_held(m, 6, clock_now), "a connection of the database keeps the hold");
	(void) sift_maint_db_connect_failed(m, clock_now, 6);
	clock_now += SIFT_MAINT_CONNECT_BACKOFF_MAX_US + 1;
	SIFT_CHECKF(sift_maint_db_held(m, 6, clock_now), "a refused connection keeps the hold past its backoff");
	for (Oid db = 100; db < 100 + SIFT_MAINT_DBSTATE; db++)
		(void) sift_maint_db_connect_failed(m, clock_now, db);
	SIFT_CHECKF(sift_maint_db_held(m, 6, clock_now), "the backoffs of other databases never take the entry of a hold");
	sift_maint_db_release(m, 6);
	SIFT_CHECKF(!sift_maint_db_held(m, 6, clock_now), "the last hold that ends lets the database go");
}

/* Dynamic mode: the first request found no worker slot; the same request again starts one, though it coalesces */
static void
test_coalesced_kick(void)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_SLAB_FLUSH);

	fresh(4);
	spawn_ok = false;
	SIFT_CHECK(sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(spawns == 1);
	spawn_ok = true;
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r);
	SIFT_CHECKF(spawns == 2, "a coalesced request with no worker for its database starts one: %d spawns", spawns);
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r);
	SIFT_CHECKF(spawns == 2, "and none once one is there: %d spawns", spawns);
}

/* A step that found its lock busy is due again within SIFT_MAINT_DEFER_US: no kick starts a worker for it before then, so the worker of its database waits for it; a failure backed off past that does not hold one */
static void
test_busy_keeps_worker(void)
{
	SiftMaintClaim c;

	fresh(4);
	(void) enq(5, 1, SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));
	SIFT_CHECKF(!sift_maint_has_work(m, &host, 5, true) && sift_maint_kick(m, &host) == SIFT_KICK_NONE, "the busy request is not runnable yet: nothing starts a worker");
	SIFT_CHECKF(sift_maint_due_soon(m, &host, 5) && !sift_maint_due_soon(m, &host, 6), "it is due soon in its database only");
	clock_now += SIFT_MAINT_BUSY_US;
	SIFT_CHECKF(sift_maint_has_work(m, &host, 5, true), "the worker that waited claims it");
	for (int i = 0; i < 12; i++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
		clock_now += sift_maint_backoff_us(m, m->slot[c.slot].failures);
	}
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECKF(!sift_maint_due_soon(m, &host, 5), "a request backed off for its failures keeps no worker");
}

/* A request of a relation a worker steps waits for that claim to end: another worker would find the lock of its table taken and put it back for SIFT_MAINT_BUSY_US */
static void
test_stepping_rel_waits(void)
{
	SiftMaintClaim a, b;

	fresh(4);
	(void) enq(5, 1, SIFT_MK_SLAB_FLUSH);
	(void) enq(5, 1, SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &a));
	SIFT_CHECKF(!sift_maint_claim(m, &host, 5, true, &b), "the other request of the relation a worker steps is not claimed");
	SIFT_CHECKF(sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED, "and starts no worker of its own");
	(void) enq(5, 2, SIFT_MK_COMPACT_PART);
	SIFT_CHECKF(sift_maint_claim(m, &host, 5, true, &b) && b.rel == 2, "a request of another relation is claimed");
	SIFT_CHECK(sift_maint_complete(m, &host, &a, SIFT_MSTEP_DONE));
	SIFT_CHECKF(sift_maint_claim(m, &host, 5, true, &a) && a.rel == 1, "the waiting request is claimed once the step of its relation ends");
}

static void
test_partition_claims(void)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_SLAB_FLUSH);
	SiftMaintTicket t;
	SiftMaintClaim a, b, c;

	fresh(2);
	for (int w = 1; w <= 2; w++)
	{
		t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
		SIFT_CHECK(sift_maint_worker_started(m, t, 5, 4240 + w, w));
	}
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_kick(m, &host) == SIFT_KICK_WOKE);
	SIFT_CHECK(woken == 6);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &a));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &b));
	SIFT_CHECK(a.part_id == 1 && b.part_id == 2);
	r.kind = SIFT_MK_PEND_DEL_FOLD;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	(void) enq(5, 1, SIFT_MK_COMPACT_PART);
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &b, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.kind == SIFT_MK_PEND_DEL_FOLD && c.part_id == 2);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &a, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
}

/* A queued tail shrink (P3) asked for again at P0 is an upgrade the launcher is woken for */
static void
test_upgrade(void)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_TAIL_SHRINK);

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	r.tier = SIFT_TIER_P0;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "a raised tier is an upgrade");
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
}

/* 1000 partitions times three kinds fit; the request refused when the queue is full is queued again when a dropped table gives its slots back */
static void
test_capacity_and_drop(void)
{
	int			full = 0;
	SiftMaintReq late = req(7, 99999, SIFT_MK_COMPACT_PART);

	fresh(4);
	for (Oid rel = 1; rel <= 1000; rel++)
		for (int k = SIFT_MK_SLAB_FLUSH; k <= SIFT_MK_COMPACT_PART; k++)
			full += enq(7, rel, k) == SIFT_ENQ_FULL;
	SIFT_CHECKF(full == 0, "3000 requests fit the queue: %d refused", full);
	for (Oid rel = 1001; m->nqueued < SIFT_MAINT_SLOTS; rel++)
		(void) enq(7, rel, SIFT_MK_SLAB_FLUSH);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &late) == SIFT_ENQ_FULL);
	sift_maint_rel_purge(m, 7, 1);
	SIFT_CHECKF(m->nqueued == SIFT_MAINT_SLOTS - 2, "the dropped relation leaves the queue and the refused request comes back: %u queued", m->nqueued);
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &late) == SIFT_ENQ_COALESCED, "the refused request is queued again");
}

/* The lease of a slow worker lapses and the slot is reaped before the worker starts */
static SiftMaintTicket
lapsed(Oid db)
{
	SiftMaintTicket t = sift_maint_worker_reserve(m, &host, db, SIFT_TIER_P0);

	SIFT_CHECK(t.worker >= 0);
	clock_now += SIFT_MAINT_LEASE_US + 1;
	sift_maint_reap(m, &host);
	SIFT_CHECK(m->worker[t.worker].state == 0);
	return t;
}

/* A late worker on a slot no one took again runs for its database: the drain of a DROP DATABASE sees it */
static void
test_late_worker_keeps_db(void)
{
	SiftMaintTicket t;

	fresh(4);
	t = lapsed(5);
	SIFT_CHECK(sift_maint_worker_started(m, t, 5, 101, 1));
	SIFT_CHECKF(m->worker[t.worker].db == 5 && sift_maint_db_workers(m, 5) == 1, "a late worker runs for its database: db %u", m->worker[t.worker].db);
}

/* A late worker never takes the slot reserved since for another worker, nor gives it back */
static void
test_late_worker_no_hijack(void)
{
	SiftMaintTicket t, t2;

	fresh(4);
	t = lapsed(5);
	t2 = sift_maint_worker_reserve(m, &host, 6, SIFT_TIER_P0);
	SIFT_CHECK(t2.worker == t.worker);
	SIFT_CHECKF(!sift_maint_worker_started(m, t, 5, 101, 1), "a late worker does not start on the slot of another");
	SIFT_CHECKF(m->worker[t.worker].state == 1 && m->worker[t.worker].db == 6, "the slot stays reserved for db 6: state %u db %u", m->worker[t.worker].state, m->worker[t.worker].db);
	fresh(4);
	t = lapsed(5);
	t2 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t2.worker == t.worker);
	sift_maint_worker_unconnected(m, &host, t, 5, false);
	SIFT_CHECKF(m->worker[t2.worker].state == 1, "a late worker that cannot connect frees no reservation of another");
}

/* A worker of a dropped database gives its slot to the request of another that a kick found no slot for: without a launcher no one else starts its worker */
static void
test_unconnected_kicks(void)
{
	SiftMaintReq r5 = req(5, 1, SIFT_MK_SLAB_FLUSH),
				r6 = req(6, 2, SIFT_MK_SLAB_FLUSH);
	SiftMaintTicket t;

	fresh(1);
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r5);
	t = spawned;
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r6);
	SIFT_CHECKF(spawns == 1 && m->worker[t.worker].db == 5, "the only slot is reserved for db 5: %d spawns", spawns);
	sift_maint_worker_unconnected(m, &host, t, 5, false);
	SIFT_CHECKF(spawns == 2 && m->worker[spawned.worker].state == 1 && m->worker[spawned.worker].db == 6,
				"the slot of the worker that could not connect goes to db 6: %d spawns, db %u", spawns, m->worker[spawned.worker].db);
	fresh(1);
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r5);
	sift_maint_worker_unconnected(m, &host, spawned, 5, false);
	SIFT_CHECKF(spawns == 1 && sift_maint_workers_taken(m) == 0, "db 5 that cannot connect backs off instead of a loop of workers: %d spawns", spawns);
}

/*
 * A worker terminated before it connected (pg_terminate_backend, or the drain of DROP DATABASE, held or not) says nothing of its database: db 5 keeps its requests and no backoff, gets no
 * new worker from that exit, and its slot goes to db 6 when db 6 waits; the next kick starts db 5 again
 */
static void
test_unconnected_terminated(void)
{
	SiftMaintReq r5 = req(5, 1, SIFT_MK_SLAB_FLUSH),
				r6 = req(6, 2, SIFT_MK_SLAB_FLUSH);
	SiftMaintTicket t;
	int			d;

	for (int both = 0; both <= 1; both++)
	{
		fresh(1);
		(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r5);
		t = spawned;
		if (both)
			(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r6);
		sift_maint_worker_unconnected(m, &host, t, 5, true);
		SIFT_CHECKF(spawns == 1 + both && (!both || m->worker[spawned.worker].db == 6), "a terminated worker of db 5 starts db 6 (%d) and no worker of its own: %d spawns", both, spawns);
		d = dbs_hash_find(m, 5);
		SIFT_CHECKF(d < 0 || (m->dbstate[d].failures == 0 && m->dbstate[d].until == 0 && m->dbstate[d].holds == 0), "a terminated worker backs db 5 off or holds it (%d)", both);
		SIFT_CHECKF(m->nqueued == 1u + both, "db 5 keeps its request (%d): %u queued", both, m->nqueued);
		if (both)
			continue;
		(void) sift_maint_kick(m, &host);
		SIFT_CHECKF(spawns == 2 && m->worker[spawned.worker].db == 5, "the next kick starts db 5 again: %d spawns", spawns);
	}
}

/*
 * A connected worker that fails (FATAL) puts its claim back with a backoff, one that is terminated (pg_terminate_backend) puts it back as one that never ran: either way its slot goes
 * to db 6 at once and db 5 gets no worker of its own, until the backoff ends or the next kick
 */
static void
test_connected_exit_kicks(void)
{
	SiftMaintReq r5 = req(5, 1, SIFT_MK_SLAB_FLUSH),
				r6 = req(6, 2, SIFT_MK_SLAB_FLUSH);
	SiftMaintClaim c;
	SiftMaintTicket t;

	for (int terminated = 0; terminated <= 1; terminated++)
		for (int both = 0; both <= 1; both++)
		{
			fresh(1);
			(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r5);
			t = spawned;
			SIFT_CHECK(sift_maint_worker_started(m, t, 5, 4242, 1) && sift_maint_claim(m, &host, 5, true, &c));
			if (both)
				(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r6);
			sift_maint_release_pid(m, &host, 4242, !terminated);
			sift_maint_worker_exit(m, t.worker, 4242);
			(void) sift_maint_kick_but(m, &host, terminated ? 5 : InvalidOid);
			SIFT_CHECKF(spawns == 1 + both && (!both || m->worker[spawned.worker].db == 6),
						"a %s worker of db 5 starts db 6 (%d) and no worker of its own: %d spawns", terminated ? "terminated" : "failed", both, spawns);
			if (!terminated || both)
				continue;
			SIFT_CHECKF(m->nqueued == 1, "db 5 keeps its request: %u queued", m->nqueued);
			(void) sift_maint_kick(m, &host);
			SIFT_CHECKF(spawns == 2 && m->worker[spawned.worker].db == 5, "the next kick starts db 5 again: %d spawns", spawns);
		}
}

/* Workers of a held database leave: the kick of the one terminated starts db 6, the release of the hold starts db 5 again */
static void
test_held_release_kicks(void)
{
	SiftMaintReq r5 = req(5, 1, SIFT_MK_SLAB_FLUSH),
				r6 = req(6, 2, SIFT_MK_SLAB_FLUSH);
	SiftMaintClaim c;
	SiftMaintTicket t;

	fresh(1);
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r5);
	t = spawned;
	SIFT_CHECK(sift_maint_worker_started(m, t, 5, 4242, 1) && sift_maint_claim(m, &host, 5, true, &c));
	(void) sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r6);
	SIFT_CHECK(sift_maint_db_hold(m, 5));
	sift_maint_release_pid(m, &host, 4242, false);
	sift_maint_worker_exit(m, t.worker, 4242);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(spawns == 2 && m->worker[spawned.worker].db == 6, "the terminated worker of held db 5 starts db 6: %d spawns", spawns);
	SIFT_CHECK(sift_maint_worker_started(m, spawned, 6, 4242, 2) && sift_maint_claim(m, &host, 6, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	sift_maint_worker_exit(m, spawned.worker, 4242);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(spawns == 2, "held db 5 gets no worker: %d spawns", spawns);
	sift_maint_db_release(m, 5);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(spawns == 3 && m->worker[spawned.worker].db == 5, "the release of db 5 starts its worker again: %d spawns", spawns);
}

/* The host calls of a kick run without the lock: the lease lapses in them and the slot is reaped, and maybe reserved again for db 6 */
static bool reserve_again;

static void
lapse_and_reap(void)
{
	clock_now += SIFT_MAINT_LEASE_US + 1;
	sift_maint_reap(m, &host);
	if (reserve_again)
		SIFT_CHECK(sift_maint_worker_reserve(m, &host, 6, SIFT_TIER_P0).worker >= 0);
}

static bool race_spawn(Oid db, SiftMaintTicket t) { lapse_and_reap(); return false; }
static int	race_other_workers(void) { lapse_and_reap(); return SIFT_MAINT_MAX_WORKERS; }

/* A reservation given back after its slot was reaped frees neither the count twice nor the reservation of another */
static void
test_reaped_ticket_not_freed(void)
{
	SiftMaintHost spawn_host = host, over_host = host;

	spawn_host.spawn = race_spawn;
	over_host.other_workers = race_other_workers;
	for (int again = 0; again <= 1; again++)
	{
		reserve_again = again;
		fresh(4);
		(void) enq(5, 1, SIFT_MK_SLAB_FLUSH);
		(void) sift_maint_kick(m, &spawn_host);
		SIFT_CHECKF(pg_atomic_read_u32(&m->active_workers) == (uint32) again && m->worker[0].state == again,
					"a failed spawn of a reaped slot: %u active, slot state %u", pg_atomic_read_u32(&m->active_workers), m->worker[0].state);
		fresh(4);
		SIFT_CHECK(sift_maint_worker_reserve(m, &over_host, 5, SIFT_TIER_P0).worker < 0);
		SIFT_CHECKF(pg_atomic_read_u32(&m->active_workers) == (uint32) again && m->worker[0].state == again,
					"a reservation over the shared limit of a reaped slot: %u active, slot state %u", pg_atomic_read_u32(&m->active_workers), m->worker[0].state);
	}
	reserve_again = false;
}

/* The worker on pid 4242 exits while the reaper asks for it, and the next worker starts on the same slot with the same pid: the live worker keeps its slot */
static bool
reuse_pid_alive(int pid)
{
	SiftMaintTicket t;

	sift_maint_worker_exit(m, 0, pid);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker == 0 && sift_maint_worker_started(m, t, 5, pid, 2));
	return false;
}

static void
test_reused_pid_not_reaped(void)
{
	SiftMaintHost reuse_host = host;
	SiftMaintTicket t;

	reuse_host.pid_alive = reuse_pid_alive;
	fresh(4);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker == 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	(void) sift_maint_reap(m, &reuse_host);
	SIFT_CHECKF(m->worker[0].state == 2 && pg_atomic_read_u32(&m->active_workers) == 1,
				"a worker on a reused pid keeps its slot: state %u, %u active", m->worker[0].state, pg_atomic_read_u32(&m->active_workers));
}

/* Readers look a key up without the lock while a writer takes and frees its slot: a probe that saw the key never indexes the queue with the -1 the writer left */
static pg_atomic_uint32 probing;

static void
probe_while_freed(void *arg, int worker)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_SLAB_FLUSH);
	uint32		h = key_hash(&r);

	sift_shm_procno = worker;
	if (worker > 0)
	{
		for (int k = 0; k < 2000000; k++)
			(void) covered(m, &r, 0, 0);
		pg_atomic_fetch_sub_u32(&probing, 1);
		return;
	}
	while (pg_atomic_read_u32(&probing) > 0)
	{
		int			i;

		sift_maint_begin(m);
		slot_take(m, i = first_free(m), h);
		m->slot[i] = (SiftMaintSlot) {.db = r.db,.rel = r.rel,.kind = r.kind,.state = SIFT_SLOT_QUEUED};
		sift_maint_end(m);
		sift_maint_begin(m);
		slot_free(m, i);
		sift_maint_end(m);
	}
}

static void
test_probe_while_freed(void)
{
	fresh(4);
	pg_atomic_init_u32(&probing, 3);
	unit_run_workers(4, probe_while_freed, NULL);
	SIFT_CHECK(m->nqueued == 0 && m->khash[0] == 0);
}

static void
test_large_host(void)
{
	fresh(128);
	for (int i = 0; i < 64; i++)
		SIFT_CHECK(sift_maint_worker_reserve(m, &host, 1, SIFT_TIER_P0).worker == i);
	for (Oid db = 2; db < 202; db++)
		SIFT_CHECK(sift_maint_db_hold(m, db));
	for (Oid db = 2; db < 202; db++)
	{
		SIFT_CHECK(sift_maint_db_held(m, db, clock_now));
		sift_maint_db_release(m, db);
	}
}

static unsigned liveness_checks;

static bool
count_live(int pid)
{
	liveness_checks++;
	return host_alive(pid);
}

static void
test_multitenant_queue(void)
{
	SiftMaintHost sampled = host;
	SiftMaintClaim claim;
	enum {TENANTS = 96};

	fresh(TENANTS);
	sampled.pid_alive = count_live;
	for (Oid tenant_id = 1; tenant_id <= TENANTS; tenant_id++)
	{
		SIFT_CHECK(enq(tenant_id, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, tenant_id, true, &claim));
		SIFT_CHECK(enq(tenant_id, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_db_hold(m, tenant_id));
	}
	for (int i = 0; i < 64; i++)
		SIFT_CHECK(sift_maint_kick(m, &sampled) == SIFT_KICK_NONE);
	SIFT_CHECK(liveness_checks == 1);
	SIFT_CHECK(enq(TENANTS + 1, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_kick(m, &sampled) == SIFT_KICK_SPAWNED);
	SIFT_CHECK(liveness_checks == 1);
}

/* Multi-partition requests that widen to part_id=0 and CLAIMED slots with rerun=1 hit covered() without bumping seq; read-only kick keeps seq flat */
static void
test_covered_fastpath_and_kick_seq(void)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_SPLIT_PART);
	SiftMaintClaim c;
	uint32 seq0;
	uint64 locked0, fast0 = 0;

	fresh(4);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	locked0 = m->stats.coalesced;
	seq0 = pg_atomic_read_u32(&m->seq);
	for (int p = 1; p <= 500; p++)
	{
		r.part_id = (uint64) p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	}
	for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
		fast0 += pg_atomic_read_u64(&m->coalesced[i].n);
	SIFT_CHECKF(m->stats.coalesced == locked0 && fast0 == 500 && pg_atomic_read_u32(&m->seq) == seq0,
				"widened part_id=0 hit covered(): locked=%llu fast=%llu seq=%u/%u",
				(unsigned long long) m->stats.coalesced, (unsigned long long) fast0,
				pg_atomic_read_u32(&m->seq), seq0);

	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	locked0 = m->stats.coalesced;
	seq0 = pg_atomic_read_u32(&m->seq);
	for (int p = 1; p <= 100; p++)
	{
		r.part_id = (uint64) p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	}
	SIFT_CHECKF(m->stats.coalesced == locked0 && pg_atomic_read_u32(&m->seq) == seq0,
				"claimed slot with rerun=1 hit covered(): locked=%llu seq=%u/%u",
				(unsigned long long) m->stats.coalesced, pg_atomic_read_u32(&m->seq), seq0);
	SIFT_CHECK(sift_maint_kick(m, &host) == SIFT_KICK_NONE);
	SIFT_CHECKF(pg_atomic_read_u32(&m->seq) == seq0, "read-only kick kept seq flat: %u/%u", pg_atomic_read_u32(&m->seq), seq0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

static void
test_slots_65536_and_coalesce_75pct(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	uint32		occ75 = (SIFT_MAINT_SLOTS * 3) / 4;

	SIFT_CHECKF(SIFT_MAINT_SLOTS == 65536, "SIFT_MAINT_SLOTS must be 65536 (got %d)", SIFT_MAINT_SLOTS);
	fresh(4);
	/* Cross int16 boundary (32768) with 40000 distinct relations */
	for (Oid rel = 1; rel <= 40000; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	for (Oid rel = 32768; rel <= 40000; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_COALESCED);
	for (int i = 0; i < 100; i++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Fill past 75% occupancy with per-partition SLAB_FLUSH requests */
	fresh(4);
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	for (uint64 p = 1; p <= 1000; p++)
	{
		r.part_id = p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	for (Oid rel = 2; m->nqueued < occ75; rel++)
	{
		r = req(7, rel, SIFT_MK_SLAB_FLUSH);
		r.part_id = 1;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == occ75);

	/* Next request past 75% occupancy collapses queued parallel slots and coalesces to part_id = 0 */
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	r.part_id = 1001;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(m->nqueued == occ75 - 999, "1000 partitions of rel 1 must collapse to 1 slot: nqueued=%u", m->nqueued);
	for (Oid rel = occ75; m->nqueued < occ75; rel++)
	{
		r = req(7, rel, SIFT_MK_COMPACT_PART);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == occ75);
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	r.part_id = 1002;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	r = req(7, 2, SIFT_MK_PEND_DEL_FOLD);
	r.part_id = 99;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 100;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED,
				"PEND_DEL_FOLD past 75%% must coalesce to relation-level part_id=0");

	/* Overflow all 65536 slots + refused[64], verify rescan_needed is set and cleared only after drain */
	fresh(4);
	for (Oid rel = 1; rel <= SIFT_MAINT_SLOTS; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	for (Oid rel = SIFT_MAINT_SLOTS + 1; rel <= SIFT_MAINT_SLOTS + SIFT_MAINT_REFUSED + 8; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_FULL);
	SIFT_CHECKF(m->rescan_needed && !sift_maint_idle(m), "refuse must set rescan_needed and keep queue non-idle");
	SIFT_CHECKF(!sift_maint_take_rescan(m, 7), "rescan must wait while queue is full and refused[] is non-empty");

	/* Drain first 64 slots via claim+complete (requeues refused[64]), then purge db 8 / remaining rels */
	for (int k = 0; k < SIFT_MAINT_REFUSED; k++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
	SIFT_CHECK(m->nrefused == 0);
	/* Keep rescan_needed blocked while occupancy >= 75% */
	SIFT_CHECKF(!sift_maint_take_rescan(m, 7), "rescan must wait while occupancy >= 75%%");
	/* Drain whole db quickly by dequeuing remaining slots */
	while (m->nqueued > 0)
	{
		int			i = m->queued[m->nqueued - 1];

		dequeue(m, &m->slot[i]);
		slot_free(m, i);
	}
	SIFT_CHECK(m->nqueued == 0 && m->nrefused == 0);
	SIFT_CHECKF(!sift_maint_idle(m), "queue with rescan_needed still pending must not be idle");
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED, "kick spawns worker for rescan_needed db");
	SIFT_CHECKF(sift_maint_take_rescan(m, 7) && !m->rescan_needed, "take_rescan clears rescan_needed once drained");
	sift_maint_worker_free(m, 0);
	SIFT_CHECK(sift_maint_idle(m));
}

static void
test_l0_backoff_and_watchdog(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	TimestampTz l0_max;
	TimestampTz compact_max;

	fresh(4);
	/* L0 drain kinds cap backoff at 30s; compaction caps at 3600s */
	l0_max = (TimestampTz) SIFT_MAINT_L0_BACKOFF_MAX_MS * 1000;
	compact_max = (TimestampTz) SIFT_MAINT_BACKOFF_MAX_MS * 1000;
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_SLAB_FLUSH, 20) == l0_max);
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_PEND_DEL_FOLD, 20) == l0_max);
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_COMPACT_PART, 20) == compact_max);

	/* SIFT_MK_TRACK_SEAL is P0 and named "track_seal" */
	SIFT_CHECK(sift_maint_kind_tier(SIFT_MK_TRACK_SEAL) == SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_kind_of_name("track_seal") == SIFT_MK_TRACK_SEAL);
	SIFT_CHECK(sift_maint_kind_tier(SIFT_MK_DERIVED_REFRESH) == SIFT_TIER_P1);
	SIFT_CHECK(sift_maint_kind_of_name("derived_refresh") == SIFT_MK_DERIVED_REFRESH);

	/* Compaction/scope backoff on rel 1 does not delay L0 drain on rel 1 */
	SIFT_CHECK(enq(7, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(enq(7, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(7, 1, SIFT_MK_PEND_DEL_FOLD) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) &&
			   (c.kind == SIFT_MK_SLAB_FLUSH || c.kind == SIFT_MK_PEND_DEL_FOLD));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) &&
			   (c.kind == SIFT_MK_SLAB_FLUSH || c.kind == SIFT_MK_PEND_DEL_FOLD));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	/* Compact stays backed off until its backoff window elapses */
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));

	/* Backoff-hit watchdog wakes SLAB_FLUSH after SIFT_MAINT_L0_WATCHDOG_HITS coalesces */
	fresh(4);
	r = req(7, 2, SIFT_MK_SLAB_FLUSH);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_SLAB_FLUSH);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	for (int hit = 1; hit < SIFT_MAINT_L0_WATCHDOG_HITS; hit++)
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_SLAB_FLUSH);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Explicit wake_backoff immediately overrides active PEND_DEL_FOLD backoff */
	r = req(7, 3, SIFT_MK_PEND_DEL_FOLD);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_PEND_DEL_FOLD);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	r.wake_backoff = true;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_PEND_DEL_FOLD);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* TRACK_SEAL (P0) claims ahead of COMPACT_PART (P1) */
	SIFT_CHECK(enq(7, 4, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(7, 4, SIFT_MK_TRACK_SEAL) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_TRACK_SEAL);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

/* Tier upgrade and wake_backoff clear non-failure defer timers, preserve failure backoff, and bypass covered() while deferred */
static void
test_defer_wake_and_covered(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	uint32		seq0;

	/* Higher-tier upgrade clears defer timer when failures == 0 */
	fresh(4);
	r = req(7, 10, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));
	SIFT_CHECK(m->slot[c.slot].failures == 0 && m->slot[c.slot].not_before > clock_now);
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	r.tier = SIFT_TIER_P0;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "tier upgrade clears defer timer when failures == 0");
	SIFT_CHECK(m->slot[c.slot].not_before == 0 && m->slot[c.slot].backoff_hits == 0);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.tier == SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* wake_backoff bypasses covered() when not_before != 0 and clears defer timer when failures == 0 */
	r = req(7, 11, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));
	SIFT_CHECK(m->slot[c.slot].not_before > clock_now);
	/* Non-wake request at same tier is still covered() without touching seq */
	seq0 = pg_atomic_read_u32(&m->seq);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(pg_atomic_read_u32(&m->seq) == seq0 && m->slot[c.slot].not_before > clock_now);
	/* wake_backoff request is NOT suppressed by covered() and clears not_before */
	r.wake_backoff = true;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "wake_backoff clears defer timer on non-l0-drain slot");
	SIFT_CHECK(m->slot[c.slot].not_before == 0 && m->slot[c.slot].backoff_hits == 0);
	/* Once not_before == 0, wake_backoff is covered() on the fast path */
	seq0 = pg_atomic_read_u32(&m->seq);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(pg_atomic_read_u32(&m->seq) == seq0);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Failure backoff (failures > 0) preserves not_before on both tier upgrade and wake_backoff for non-l0-drain kinds */
	r = req(7, 12, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(m->slot[c.slot].failures == 1 && m->slot[c.slot].not_before > clock_now);
	r.tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECKF(m->slot[c.slot].not_before > clock_now && !sift_maint_claim(m, &host, 7, true, &c),
				"tier upgrade preserves failure backoff when failures > 0");
	r.wake_backoff = true;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(m->slot[c.slot].not_before > clock_now && !sift_maint_claim(m, &host, 7, true, &c),
				"wake_backoff preserves failure backoff on non-l0-drain slot when failures > 0");
}

/* A request asked again in one transaction keeps the higher tier: an earlier P2 compaction does not pin a later P0 L0 breach, and a default tier resolves to the tier of its kind */
static void
test_req_merge(void)
{
	SiftMaintReq prev = {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2};

	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P0,.urgency = 24,.wake_backoff = true});
	SIFT_CHECK(prev.tier == SIFT_TIER_P0 && prev.urgency == 24 && prev.wake_backoff);
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2});
	SIFT_CHECK(prev.tier == SIFT_TIER_P0 && prev.urgency == 24 && prev.wake_backoff);
	prev = (SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2};
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_MAINT_TIER_DEFAULT,.urgency = 1000});
	SIFT_CHECK(prev.tier == SIFT_TIER_P1 && prev.urgency == 1000);
	prev = (SiftMaintReq) {.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT};
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT});
	SIFT_CHECK(prev.tier == SIFT_TIER_P3);
}

static int	dead_pid_val = 9999;
static int	dead_self_pid(void) { return dead_pid_val; }
static bool dead_holder_alive(int pid) { return pid == 4242; }

/* A held relation is skipped by claim and due_soon, wakes on active claim completion, and is reaped if its holder dies */
static void
test_rel_hold(void)
{
	SiftMaintClaim c;
	SiftMaintHost dead_host = host;
	SiftMaintReq r;

	fresh(4);
	r = req(5, 100, SIFT_MK_COMPACT_PART);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_rel_claimed(m, 5, 100));

	/* Second request on another rel (101) stays claimable while 100 is held */
	SIFT_CHECK(enq(5, 101, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, 100, 7));
	SIFT_CHECK(sift_maint_rel_held_locked(m, 5, 100));
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 101));

	/* Completing the active claim on 100 wakes the waiter */
	woken = 0;
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK((woken & (1U << 7)) != 0);
	SIFT_CHECK(!sift_maint_rel_claimed(m, 5, 100));

	/* Re-enqueued request on held 100 is not claimed or considered due_soon, while 101 is claimed */
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.rel == 101);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(!sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c));

	/* Releasing the hold lets 100 be claimed again */
	sift_maint_rel_release(m, &host, 5, 100);
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 100));
	SIFT_CHECK(sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* A hold from a dead pid is cleared by sift_maint_reap */
	dead_host.self_pid = dead_self_pid;
	dead_host.pid_alive = dead_holder_alive;
	SIFT_CHECK(sift_maint_rel_hold(m, &dead_host, 5, 102, 3));
	SIFT_CHECK(sift_maint_rel_held_locked(m, 5, 102));
	(void) sift_maint_reap(m, &dead_host);
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 102));
	SIFT_CHECK(m->rel_holds_active == 0);
}

static void
test_rel_has_other(void)
{
	SiftMaintClaim c = {0};
	SiftMaintReq r1 = {.db = 5, .rel = 200, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_TIER_P1, .part_id = 1};
	SiftMaintReq r2 = {.db = 5, .rel = 200, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_TIER_P1, .part_id = 2};

	fresh(4);
	SIFT_CHECK(!sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, 1));
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r1) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, c.part_id));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(!sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, c.part_id));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_req_merge();
	test_busy_db();
	test_large_host();
	test_multitenant_queue();
	test_covered_fastpath_and_kick_seq();
	test_held_db();
	test_hold_count();
	test_coalesced_kick();
	test_busy_keeps_worker();
	test_stepping_rel_waits();
	test_partition_claims();
	test_upgrade();
	test_capacity_and_drop();
	test_slots_65536_and_coalesce_75pct();
	test_late_worker_keeps_db();
	test_late_worker_no_hijack();
	test_unconnected_kicks();
	test_unconnected_terminated();
	test_connected_exit_kicks();
	test_held_release_kicks();
	test_reaped_ticket_not_freed();
	test_reused_pid_not_reaped();
	test_l0_backoff_and_watchdog();
	test_defer_wake_and_covered();
	test_rel_hold();
	test_rel_has_other();
#ifndef __SANITIZE_THREAD__
	/* the read of covered() races the writer by design (a seqlock): ThreadSanitizer reports every one */
	test_probe_while_freed();
#endif
	free(m);
	return sift_check_summary();
}
