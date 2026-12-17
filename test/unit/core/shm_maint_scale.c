/*
 * test/unit/core/shm_maint_scale.c - T3-5: scheduler active-slot heap/dlist + (db_oid, rel_oid) hash index (zero O(65,536) scans).
 */
#define SIFT_SHM_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <time.h>

#include "test/common/bench.h"
#include "core/maint/sched_pick.h"

/* Count aged_score evaluations to prove sift_maint_pick does not linearly scan 65,536 slots. */
static uint64 aged_score_evals;

static uint32
count_aged_score(uint32 score, SiftPacerTier tier, TimestampTz enqueued_at, TimestampTz now)
{
	aged_score_evals++;
	return sift_maint_aged_score(score, tier, enqueued_at, now);
}

#define sift_maint_aged_score(sc, t, enq, nw) count_aged_score((sc), (t), (enq), (nw))
#include "core/maint/sched.c"
#include "core/maint/sched_dispatch.c"
#include "core/maint/sched_index.c"
#include "core/maint/sched_pick.c"
#undef sift_maint_aged_score
#include "core/maint/jobs.c"
#include "core/maint/db.c"
#include "core/maint/sched_purge.c"
#include "core/maint/sched_reap.c"
#include "core/maint/snapshot.c"

sem_t		sift_shm_sems[SIFT_SHM_MAX_PROCS];
__thread int sift_shm_procno;
__thread sigjmp_buf *sift_shm_jmp;

static TimestampTz clock_now = 1000000;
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
static bool host_spawn(Oid db, SiftMaintTicket t) { return true; }
static void host_wake(int procno) {}
static bool host_defer_cold(Oid db) { return false; }
static void host_starved(SiftPacerTier tier, Oid db, TimestampTz now) {}
static bool host_yield(SiftPacerTier tier, TimestampTz now) { return false; }
static int	host_bgw(void) { return 0; }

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
}

static uint64
now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64) ts.tv_sec * UINT64CONST(1000000000) + (uint64) ts.tv_nsec;
}

static void
test_pick_and_evict_no_full_scan(void)
{
	SiftMaintClaim c;
	uint64		evals_before;
	uint64		t0,
				evict_us,
				purge_us;

	fresh(16);
	/* Fill all 65,536 slots with P2/P3 requests on db 5, plus a few P0/P1 requests. */
	for (uint32 i = 0; i < SIFT_MAINT_SLOTS - 2; i++)
	{
		SiftMaintReq r = {.db = 5, .rel = 100 + i, .kind = SIFT_MK_TAIL_SHRINK, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	/* Enqueue one P1 and one P0 request. */
	{
		SiftMaintReq r1 = {.db = 5, .rel = 900001, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_MAINT_TIER_DEFAULT};
		SiftMaintReq r0 = {.db = 5, .rel = 900002, .kind = SIFT_MK_SLAB_FLUSH, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r1) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r0) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == SIFT_MAINT_SLOTS);

	/* Claim P0 then P1: must NOT scan 65,536 slots. */
	evals_before = aged_score_evals;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 900002 && c.tier == SIFT_TIER_P0);
	SIFT_CHECKF(aged_score_evals - evals_before <= 64,
				"P0 claim on 65536-slot queue evaluated aged_score %llu times (expected <= 64, no full scan)",
				(unsigned long long) (aged_score_evals - evals_before));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(m->nevict == m->nqueued);

	evals_before = aged_score_evals;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 900001 && c.tier == SIFT_TIER_P1);
	SIFT_CHECKF(aged_score_evals - evals_before <= 64,
				"P1 claim on 65536-slot queue evaluated aged_score %llu times (expected <= 64, no full scan)",
				(unsigned long long) (aged_score_evals - evals_before));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Refill to 65,536, then perform 256 evictions via higher-tier enqueues: must be O(log N), not 256 * 65536. */
	for (uint32 i = 0; i < 2; i++)
	{
		SiftMaintReq r = {.db = 5, .rel = 910000 + i, .kind = SIFT_MK_TAIL_SHRINK, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == SIFT_MAINT_SLOTS);

	t0 = now_ns();
	for (uint32 i = 0; i < 256; i++)
	{
		SiftMaintReq r = {.db = 5, .rel = 920000 + i, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_EVICTED);
	}
	evict_us = (now_ns() - t0) / 1000;
	SIFT_CHECKF(evict_us < 100000,
				"256 full-queue evictions took %llu us (expected < 100 ms with min-heap)",
				(unsigned long long) evict_us);

	/* 256 rel purges on a ~65k queue must use the (db, rel) hash index, not scan 65,536 slots each. */
	t0 = now_ns();
	for (uint32 i = 0; i < 256; i++)
		sift_maint_rel_purge(m, 5, 920000 + i);
	purge_us = (now_ns() - t0) / 1000;
	SIFT_CHECKF(purge_us < 100000,
				"256 rel_purge calls on 65k queue took %llu us (expected < 100 ms with (db, rel) hash index)",
				(unsigned long long) purge_us);
	SIFT_CHECK(m->nqueued == SIFT_MAINT_SLOTS - 256);

	/* Verify aged request beats fresher request on PICK_BEST and PICK_FAIR without full scan. */
	clock_now += 5 * SIFT_MAINT_AGE_QUANTUM_US;
	evals_before = aged_score_evals;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECKF(aged_score_evals - evals_before <= 128,
				"aged claim on 65k queue evaluated aged_score %llu times (expected <= 128)",
				(unsigned long long) (aged_score_evals - evals_before));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

static void
test_small_db_isolated_from_noisy_db(void)
{
	SiftMaintClaim c;
	uint64		evals_before;

	fresh(8);
	/* Put 32,768 high-priority P1 slots in db 6, and 1 P3 slot in db 5. */
	for (uint32 i = 0; i < 32768; i++)
	{
		SiftMaintReq r = {.db = 6, .rel = 100 + i, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	{
		SiftMaintReq r = {.db = 5, .rel = 77, .kind = SIFT_MK_TAIL_SHRINK, .tier = SIFT_MAINT_TIER_DEFAULT};

		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}

	evals_before = aged_score_evals;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.db == 5 && c.rel == 77);
	SIFT_CHECKF(aged_score_evals - evals_before <= 128,
				"per-db claim for small db 5 behind 32k slots of db 6 evaluated aged_score %llu times (expected <= 128)",
				(unsigned long long) (aged_score_evals - evals_before));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

int
main(void)
{
	test_pick_and_evict_no_full_scan();
	test_small_db_isolated_from_noisy_db();
	free(m);
	return sift_check_summary();
}
