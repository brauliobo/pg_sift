/*
 * test/unit/core/maint/l1_safety.c - Wave L-1 Part A unit tests:
 *   1. SIFT_MSTEP_MORE fair-share scheduling & non-saturation (K=1 vs K=20 scale ratio)
 *   2. Heavy compaction claims for different partitions serialize per relation
 *   3. SIFT_MK_QUARANTINE_MARK preservation on 65,536-slot queue saturation & refused[64] overflow boundaries
 */
#define SIFT_SHM_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/maint/sched.c"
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
static SiftMaintShmem *m;

void		sift_horizon_ring_init(SiftStandbyHorizon *r) { memset(r, 0, sizeof(*r)); }
void		sift_shm_wake(int procno) {}
void		sift_shm_before_exit(void (*fn) (int, Datum)) {}

static TimestampTz host_now(void) { return clock_now; }
static int	host_pid(void) { return 4242; }
static bool host_alive(int pid) { return true; }
static bool host_dead(int pid) { return false; }
static bool host_spawn(Oid db, SiftMaintTicket t) { return true; }
static void host_wake(int procno) {}
static bool host_defer_cold(Oid db) { return false; }
static void host_starved(SiftPacerTier tier, Oid db, TimestampTz now) {}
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
	clock_now = 1000000;
}

static SiftMaintEnq
enq(Oid db, Oid rel, SiftMaintKind kind)
{
	SiftMaintReq r = {.db = db,.rel = rel,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT};

	return sift_maint_enqueue(m, &host, &r);
}

/* 1. SIFT_MSTEP_MORE keeps only the wait age, never saturates at 9999, and yields to TAIL_SHRINK & K=1..20 peers */
static int
measure_mstep_more_claims_to_serve_all(int k_peers)
{
	SiftMaintClaim c;
	bool	   *seen = calloc((size_t) (k_peers + 3), sizeof(bool));
	int			remaining = k_peers + 1;	/* TAIL_SHRINK (rel 2) + k_peers (rels 10..10+k_peers-1) */
	int			claims = 0;

	fresh(2);
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	for (int p = 0; p < k_peers; p++)
		SIFT_CHECK(enq(5, (Oid) (10 + p), SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);

	/* Advance past aging quantum so TAIL_SHRINK is eligible for PICK_FAIR */
	clock_now += SIFT_MAINT_AGE_QUANTUM_US + 1000;
	while (remaining > 0 && claims < 256)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
		claims++;
		if (c.rel == 1)
		{
			/* Multi-step job never completes; verify its run time never counts as wait and its aged score never hits 9999 */
			TimestampTz claimed_at = clock_now;

			clock_now += 1000000;
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
			SIFT_CHECKF(m->slot[c.slot].enqueued_at == c.enqueued_at + (clock_now - claimed_at),
						"SIFT_MSTEP_MORE keeps the wait age, without the run time");
			SIFT_CHECKF(sift_maint_aged_score(m->slot[c.slot].score, SIFT_TIER_P1, m->slot[c.slot].enqueued_at, clock_now) < SIFT_MAINT_AGED_MAX,
						"SIFT_MSTEP_MORE must not saturate at 9999");
		}
		else
		{
			int idx = c.rel == 2 ? 0 : (int) (c.rel - 10 + 1);

			if (!seen[idx])
			{
				seen[idx] = true;
				remaining--;
			}
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
		}
	}
	SIFT_CHECKF(remaining == 0, "all K=%d peers and TAIL_SHRINK must be served (remaining=%d, claims=%d)", k_peers, remaining, claims);
	free(seen);
	return claims;
}

static void
test_mstep_more_fairness_and_scale(void)
{
	int			c1 = measure_mstep_more_claims_to_serve_all(1);
	int			c20 = measure_mstep_more_claims_to_serve_all(20);

	SIFT_CHECKF(c1 <= SIFT_MAINT_FAIR_EVERY + 2, "K=1 served within 1 fair round (%d claims)", c1);
	SIFT_CHECKF(c20 <= 20 + SIFT_MAINT_FAIR_EVERY + 2, "K=20 served linearly without starvation (%d claims)", c20);
}

/* 3. Queue saturation (65,536 + refused[64]) preserves SIFT_MK_QUARANTINE_MARK */
static void
test_quarantine_mark_queue_saturation(void)
{
	SiftMaintClaim c;
	int			qmarks = 0;

	fresh(4);
	/* Fill all 65,536 slots with P1 requests */
	for (Oid rel = 1; rel <= SIFT_MAINT_SLOTS; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);

	/* Quarantining rel 70001 evicts a P1 slot and gets score 29999 */
	SIFT_CHECK(enq(7, 70001, SIFT_MK_QUARANTINE_MARK) == SIFT_ENQ_EVICTED);
	SIFT_CHECK(m->rescan_needed);

	/* Fill remaining slots with SIFT_MK_QUARANTINE_MARK so all 65,536 slots are QUARANTINE_MARK */
	for (Oid rel = 70002; rel < 70002 + SIFT_MAINT_SLOTS - 1; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_QUARANTINE_MARK) == SIFT_ENQ_EVICTED);

	/* Boundary: at_limit 64 QUARANTINE_MARKs enter refused[64]; over_limit lower-score P1/P3 cannot overwrite them */
	for (Oid rel = 200001; rel <= 200000 + SIFT_MAINT_REFUSED; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_QUARANTINE_MARK) == SIFT_ENQ_FULL);
	SIFT_CHECK(m->nrefused == SIFT_MAINT_REFUSED);
	for (Oid rel = 300001; rel <= 300020; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_FULL);
	for (uint32 k = 0; k < m->nrefused; k++)
		qmarks += m->refused[k].kind == SIFT_MK_QUARANTINE_MARK;
	SIFT_CHECKF(qmarks == SIFT_MAINT_REFUSED, "all %d refused QUARANTINE_MARK entries preserved (got %d)", SIFT_MAINT_REFUSED, qmarks);

	/* Even a P0 SLAB_FLUSH cannot evict SIFT_MK_QUARANTINE_MARK from the 65,536-slot queue */
	SIFT_CHECK(enq(7, 400001, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_FULL);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_QUARANTINE_MARK);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(m->nrefused == SIFT_MAINT_REFUSED - 1);
}

static void
test_heavy_claims_are_serial_per_relation(void)
{
	SiftMaintReq r = {.db = 5,.rel = 1,.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_MAINT_TIER_DEFAULT};
	SiftMaintClaim a, b, c;

	fresh(4);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &a));
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &b));
	r.part_id = a.part_id;
	r.tier = SIFT_TIER_P0;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &b));
	r.rel = 2;
	r.tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &b) && b.rel == 2);
	SIFT_CHECK(sift_maint_complete(m, &host, &a, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 1 && c.tier == SIFT_TIER_P0 && c.part_id == a.part_id);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &b) && b.rel == 1 && b.part_id != a.part_id);
}

static void
test_collapse_keeps_backoff(SiftMaintKind kind, SiftMaintStep result, bool retry)
{
	SiftMaintReq r = {.db = 5,.rel = 1,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT,.part_id = 1};
	SiftMaintClaim c;
	TimestampTz due;
	uint32		failures = retry || result == SIFT_MSTEP_FAILED;

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 1);
	if (retry)
	{
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
		clock_now = m->slot[c.slot].not_before;
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	}
	SIFT_CHECK(sift_maint_complete(m, &host, &c, result));
	due = m->slot[c.slot].not_before;
	SIFT_CHECK(due > clock_now && m->slot[c.slot].failures == failures);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	for (Oid rel = 1; rel < SIFT_MAINT_COALESCE_OCCUPANCY - 1; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->nqueued == SIFT_MAINT_COALESCE_OCCUPANCY && m->npart_queued == 2);
	SIFT_CHECK(enq(7, SIFT_MAINT_COALESCE_OCCUPANCY, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->nqueued == SIFT_MAINT_COALESCE_OCCUPANCY && m->npart_queued == 0);
	r.part_id = 0;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	clock_now = due - 1;
	SIFT_CHECKF(!sift_maint_has_work(m, &host, 5, true), "collapsed kind %d after result %d became runnable early", kind, result);
	clock_now = due;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
	SIFT_CHECKF(c.failures == failures, "collapsed kind %d after result %d lost failure count", kind, result);
}

static void
collapse_onto_claim(void)
{
	for (Oid rel = 1; rel < SIFT_MAINT_COALESCE_OCCUPANCY - 1; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->npart_queued == 1 && m->nqueued + m->nclaimed == SIFT_MAINT_COALESCE_OCCUPANCY);
	SIFT_CHECK(enq(7, SIFT_MAINT_COALESCE_OCCUPANCY, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->npart_queued == 0 && m->nclaimed == 1);
}

static void
test_claimed_collapse_keeps_backoff(SiftMaintKind kind)
{
	const struct
	{
		SiftMaintStep partition_result;
		SiftMaintStep merged_result;
		uint32		naptime_ms;
		TimestampTz delay;
		uint32		failures;
		uint32		destination_failures;
	} cases[] = {
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_BUSY,   1000, 2000000,           1, 0},
		{SIFT_MSTEP_BUSY,   SIFT_MSTEP_FAILED,  200, SIFT_MAINT_BUSY_US, 1, 0},
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_FAILED, 1000, 4000000,           2, 0},
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_DONE,   1000, 2000000,           1, 0},
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE,   1000, 2000000,           1, 0},
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_DONE,   1000, 2000000,           1, 3},
		{SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE,   1000, 2000000,           1, 3},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		SiftMaintReq r = {.db = 5,.rel = 1,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT,.part_id = 1};
		SiftMaintClaim c = {0};
		TimestampTz due;

		fresh(4);
		sift_maint_set_limits(m, 4, cases[i].naptime_ms);
		due = clock_now + cases[i].delay;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 1);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, cases[i].partition_result));
		r.part_id = 0;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		sift_maint_set_limits(m, 4, cases[i].destination_failures ? 100 : cases[i].naptime_ms);
		for (uint32 attempt = 0; attempt < cases[i].destination_failures; attempt++)
		{
			SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
			clock_now += sift_maint_kind_backoff_us(m, kind, attempt + 1);
		}
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
		SIFT_CHECK(c.failures == cases[i].destination_failures);
		collapse_onto_claim();
		SIFT_CHECK(sift_maint_complete(m, &host, &c, cases[i].merged_result));
		clock_now = due - 1;
		SIFT_CHECKF(!sift_maint_has_work(m, &host, 5, true),
					"collapsed kind %d after claimed result %d became runnable early", kind, cases[i].merged_result);
		clock_now = due;
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
		SIFT_CHECKF(c.failures == cases[i].failures,
					"collapsed kind %d after claimed result %d kept %u failures, expected %u (prior %u)",
					kind, cases[i].merged_result, c.failures, cases[i].failures, cases[i].destination_failures);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
		clock_now += sift_maint_kind_backoff_us(m, kind, cases[i].failures + 1);
		SIFT_CHECKF(m->slot[c.slot].not_before == clock_now,
					"collapsed kind %d after claimed result %d gave the next failure the wrong backoff (prior %u)",
					kind, cases[i].merged_result, cases[i].destination_failures);
		clock_now = m->slot[c.slot].not_before;
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.failures == 0);
	}
}

static void
test_recovered_collapse_keeps_backoff(SiftMaintKind kind)
{
	const SiftMaintHost reaper = {.now = host_now, .pid_alive = host_dead, .wake = host_wake};
	const struct
	{
		const char *path;
		bool		failed;
		bool		reap;
	} cases[] = {
		{"termination", false, false},
		{"error",        true,  false},
		{"reap",         true,  true},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		SiftMaintReq r = {.db = 5,.rel = 1,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT,.part_id = 1};
		SiftMaintClaim c = {0};
		TimestampTz due;
		int reclaimed;

		fresh(4);
		sift_maint_set_limits(m, 4, 200);
		due = clock_now + SIFT_MAINT_DEFER_US;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 1);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));
		r.part_id = 0;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
		collapse_onto_claim();
		reclaimed = cases[i].reap ? sift_maint_reap(m, &reaper) : sift_maint_release_pid(m, &host, host_pid(), cases[i].failed);
		SIFT_CHECKF(reclaimed == 1, "worker %s reclaimed %d slots", cases[i].path, reclaimed);
		clock_now = due - 1;
		SIFT_CHECKF(!sift_maint_has_work(m, &host, 5, true),
					"collapsed kind %d after worker %s became runnable early", kind, cases[i].path);
		clock_now = due;
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.part_id == 0);
		SIFT_CHECKF(c.failures == (uint32) cases[i].failed,
					"collapsed kind %d after worker %s has %u failures", kind, cases[i].path, c.failures);
	}
}

int
main(void)
{
	const SiftMaintKind drains[] = {SIFT_MK_SLAB_FLUSH, SIFT_MK_PEND_DEL_FOLD};

	test_heavy_claims_are_serial_per_relation();
	test_mstep_more_fairness_and_scale();
	test_quarantine_mark_queue_saturation();
	for (int i = 0; i < lengthof(drains); i++)
	{
		test_collapse_keeps_backoff(drains[i], SIFT_MSTEP_FAILED, false);
		test_collapse_keeps_backoff(drains[i], SIFT_MSTEP_BUSY, false);
		test_collapse_keeps_backoff(drains[i], SIFT_MSTEP_BUSY, true);
		test_claimed_collapse_keeps_backoff(drains[i]);
		test_recovered_collapse_keeps_backoff(drains[i]);
	}
	free(m);
	return sift_check_summary();
}
