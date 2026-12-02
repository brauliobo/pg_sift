/*
 * test/unit/core/maint/preempt_pacer.c - Verify P0 starvation yield signaling and fast-lane slot reservation.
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
static int	starved_by_tier[SIFT_TIERS];
static SiftMaintShmem *m;

void sift_horizon_ring_init(SiftStandbyHorizon *r) { memset(r, 0, sizeof(*r)); }
void sift_shm_wake(int procno) {}
void sift_shm_before_exit(void (*fn) (int, Datum)) {}

static TimestampTz host_now(void) { return clock_now; }
static int host_pid(void) { return 4242; }
static bool host_alive(int pid) { return true; }
static bool host_spawn(Oid db, SiftMaintTicket t) { spawns++; return true; }
static void host_wake(int procno) {}
static bool host_defer_cold(void) { return false; }
static void host_starved(SiftPacerTier tier, TimestampTz now) { starved_by_tier[tier]++; }
static bool host_yield(SiftPacerTier tier, TimestampTz now) { return false; }
static int host_bgw(void) { return 0; }

static const SiftMaintHost host = {
	.now = host_now, .self_pid = host_pid, .pid_alive = host_alive, .spawn = host_spawn,
	.wake = host_wake, .defer_cold = host_defer_cold, .note_starved = host_starved,
	.should_yield = host_yield, .bgworkers_in_use = host_bgw
};

static void
fresh(uint32 max_workers)
{
	free(m);
	SIFT_CHECK(posix_memalign((void **) &m, PG_CACHE_LINE_SIZE, sizeof(SiftMaintShmem)) == 0);
	sift_maint_shmem_init(m, 1, max_workers, 1000);
	spawns = 0;
	memset(starved_by_tier, 0, sizeof(starved_by_tier));
}

static SiftMaintEnq
enq(Oid db, Oid rel, SiftMaintKind kind)
{
	SiftMaintReq r = {.db = db, .rel = rel, .kind = kind, .tier = SIFT_MAINT_TIER_DEFAULT};

	return sift_maint_enqueue(m, &host, &r);
}

/* Urgent P0 L0 flush / pend-del fold must signal note_starved(P0) even when the DB already has a busy worker. */
static void
test_p0_signals_yield_when_db_busy(void)
{
	SiftMaintTicket t;
	SiftMaintClaim c;

	/* 1 worker in DB 5 actively running a P1 compaction on rel 1; P0 SLAB_FLUSH arrives on rel 2. */
	fresh(1);
	t = sift_maint_worker_reserve(m, &host, 5);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);

	SIFT_CHECK(enq(5, 2, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"P0 SLAB_FLUSH waiting behind busy P1 compaction on same DB must call note_starved(P0) (got %d)",
				starved_by_tier[SIFT_TIER_P0]);

	/* Also verify same-relation blocking: P0 PEND_DEL_FOLD arrives on rel 1 (stepped behind P1 compaction on rel 1). */
	fresh(2);
	t = sift_maint_worker_reserve(m, &host, 5);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);
	SIFT_CHECK(enq(5, 1, SIFT_MK_PEND_DEL_FOLD) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"P0 PEND_DEL_FOLD blocked on same relation as active P1 compaction must call note_starved(P0) (got %d)",
				starved_by_tier[SIFT_TIER_P0]);
}

/* With max_maint_workers >= 2, at least 1 fast-lane worker slot is reserved for P0/P1. */
static void
test_fast_lane_reserved_for_p0_p1(void)
{
	SiftMaintTicket t0;
	SiftMaintClaim c;

	fresh(2);
	SIFT_CHECK(enq(5, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SPLIT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(6, 3, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);

	/* Cold P2/P3 work may take at most cap - 1 = 1 slot. */
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED, "first cold worker spawns");
	SIFT_CHECKF(sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED,
				"second slot must stay reserved as fast-lane for P0/P1 when max_maint_workers=2 (spawns=%d)", spawns);
	SIFT_CHECK(spawns == 1);

	/* Urgent P0 arrives: immediately claims the reserved fast-lane slot alongside active cold worker! */
	SIFT_CHECK(enq(5, 10, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED,
				"P0 must immediately spawn on reserved fast-lane slot alongside cold worker");
	SIFT_CHECK(spawns == 2);

	/* Also verify claim_next does not let a second worker claim cold work when cap - 1 cold jobs are already running. */
	fresh(2);
	t0 = sift_maint_worker_reserve(m, &host, 5);
	SIFT_CHECK(t0.worker >= 0 && sift_maint_worker_started(m, t0, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SPLIT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier >= SIFT_TIER_P2);
	/* Second worker trying to claim while 1 cold job is running with max_workers=2 must NOT take a 2nd cold job. */
	SIFT_CHECKF(!sift_maint_claim(m, &host, 5, true, &c),
				"second worker must leave fast-lane free instead of claiming a 2nd cold job");
	/* But if P0 arrives, it CAN claim P0 immediately! */
	SIFT_CHECK(enq(5, 3, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P0,
				"fast-lane worker claims P0 immediately alongside running cold job");
}

int
main(void)
{
	test_p0_signals_yield_when_db_busy();
	test_fast_lane_reserved_for_p0_p1();
	free(m);
	return sift_check_summary();
}
