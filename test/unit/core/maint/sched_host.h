/*
 * test/unit/core/maint/sched_host.h - the fake host of the maintenance queue tests: a clock the test moves, workers that start when it asks
 * (spawns, the ticket of the last one in spawned) and pids that are all alive; fresh() makes a new queue of max_workers workers, naptime 1 s.
 */
#ifndef SIFT_UNIT_MAINT_SCHED_HOST_H
#define SIFT_UNIT_MAINT_SCHED_HOST_H

#define SIFT_SHM_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "core/maint/sched.c"
#include "core/maint/sched_kick.c"
#include "core/maint/sched_dispatch.c"
#include "core/maint/sched_index.c"
#include "core/maint/sched_pick.c"
#include "core/maint/jobs.c"
#include "core/maint/db.c"
#include "core/maint/sched_purge.c"
#include "core/maint/sched_reap.c"
#include "core/maint/snapshot.c"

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
static void host_starved(SiftPacerTier tier, Oid db, TimestampTz now) { starved++; }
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

#endif
