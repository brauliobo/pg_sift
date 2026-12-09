/*
 * test/unit/core/maint/l1_safety.c - Wave L-1 Part A unit tests:
 *   1. SIFT_MSTEP_MORE fair-share scheduling & non-saturation (K=1 vs K=20 scale ratio)
 *   2. WAL pacer first-burst charging, stale post-nap credit elimination, SIFT_PACE_FULL transitions (K=1 vs K=10 rate ratio)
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
#include "core/maint/sched_pick.c"
#include "core/maint/jobs.c"
#include "core/maint/db.c"
#include "core/maint/sched_reap.c"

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
static bool host_spawn(Oid db, SiftMaintTicket t) { return true; }
static void host_wake(int procno) {}
static bool host_defer_cold(Oid db) { return false; }
static void host_starved(SiftPacerTier tier, TimestampTz now) {}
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

/* 1. SIFT_MSTEP_MORE advances enqueued_at, never saturates at 9999, and yields to TAIL_SHRINK & K=1..20 peers */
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
			/* Multi-step job never completes; verify its enqueued_at advances and aged score never hits 9999 */
			clock_now += 1000000;
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
			SIFT_CHECKF(m->slot[c.slot].enqueued_at == clock_now, "SIFT_MSTEP_MORE must refresh enqueued_at");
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

/* 2. WAL pacer first-burst & stale post-nap credit via standalone mirror of wal_pace math */
typedef struct FakeWalPacer
{
	TimestampTz wal_t0;
	uint64		wal_base;
	uint64		wal_written;
	TimestampTz now;
	int			kbps;
} FakeWalPacer;

static void
fake_pace_begin(FakeWalPacer *p)
{
	if (p->wal_t0 == 0)
	{
		p->wal_t0 = p->now;
		p->wal_base = p->wal_written;
	}
}

static void
fake_pace_reset(FakeWalPacer *p)
{
	p->wal_t0 = 0;
	p->wal_base = 0;
}

static void
fake_wal_pace(FakeWalPacer *p)
{
	if (p->wal_t0 == 0)
	{
		p->wal_t0 = p->now;
		p->wal_base = p->wal_written;
		return;
	}
	for (;;)
	{
		uint64		wal_bytes = p->wal_written - p->wal_base;
		int64		elapsed_ms = Max((p->now - p->wal_t0) / 1000, 0);
		int			kbps = p->kbps;
		int64		wait;

		if (kbps <= 0)
		{
			p->wal_t0 = p->now;
			p->wal_base = p->wal_written;
			return;
		}
		wait = Max((int64) (wal_bytes * 1000 / ((uint64) kbps * 1024)) - elapsed_ms, 0);
		if (wait <= 0)
		{
			uint64		earned = (uint64) elapsed_ms * (uint64) kbps * 1024 / 1000;

			if (elapsed_ms > 0 && wal_bytes <= earned)
			{
				p->wal_t0 = p->now;
				p->wal_base = p->wal_written;
			}
			break;
		}
		p->now += Min(wait, 1000) * 1000;
	}
}

static void
test_wal_pacer_credit_and_scale(void)
{
	FakeWalPacer p = {.now = 1000000,.kbps = 4096};
	TimestampTz t_start,
				t1,
				t10;

	/* First burst after begin() is fully charged (not skipped by wal_t0 == 0) */
	fake_pace_begin(&p);
	t_start = p.now;
	p.wal_written += 1024 * 1024;	/* K=1: 1 MiB at 4 MiB/s -> ~250 ms */
	fake_wal_pace(&p);
	t1 = (p.now - t_start) / 1000;
	SIFT_CHECKF(t1 >= 240 && t1 <= 260, "K=1 first burst took %lld ms (expected ~250 ms)", (long long) t1);

	/* K=10: 10 MiB at 4 MiB/s -> ~2500 ms (10x growth ratio) */
	t_start = p.now;
	p.wal_written += 10 * 1024 * 1024;
	fake_wal_pace(&p);
	t10 = (p.now - t_start) / 1000;
	SIFT_CHECKF(t10 >= 9 * t1 && t10 <= 11 * t1, "K=10 scale ratio out of bounds: t1=%lld ms t10=%lld ms", (long long) t1, (long long) t10);

	/* Stale post-nap credit: nap 30s -> reset + begin -> 4 MiB burst must sleep full ~1000 ms */
	p.now += 30 * USECS_PER_SEC;
	fake_pace_reset(&p);
	fake_pace_begin(&p);
	t_start = p.now;
	p.wal_written += 4 * 1024 * 1024;
	fake_wal_pace(&p);
	SIFT_CHECKF((p.now - t_start) / 1000 >= 950, "post-nap burst had stale credit (%lld ms)", (long long) (p.now - t_start) / 1000);

	/* Sub-window idle gap (5s < 10s window) with small write must NOT bank credit for subsequent 4 MiB burst */
	p.wal_written += 1024;
	p.now += 5 * USECS_PER_SEC;
	fake_wal_pace(&p);
	t_start = p.now;
	p.wal_written += 4 * 1024 * 1024;
	fake_wal_pace(&p);
	SIFT_CHECKF((p.now - t_start) / 1000 >= 950, "sub-window idle gap banked credit (%lld ms)", (long long) (p.now - t_start) / 1000);

	/* SIFT_PACE_FULL (kbps == 0) writes 32 MiB with 0 delay, then transition to 4096 kbps does not inherit debt or credit */
	p.kbps = 0;
	t_start = p.now;
	p.wal_written += 32 * 1024 * 1024;
	fake_wal_pace(&p);
	SIFT_CHECK(p.now == t_start);
	p.kbps = 4096;
	t_start = p.now;
	p.wal_written += 4 * 1024 * 1024;
	fake_wal_pace(&p);
	SIFT_CHECKF((p.now - t_start) / 1000 >= 950 && (p.now - t_start) / 1000 <= 1050,
				"SIFT_PACE_FULL transition must neither charge idle debt nor grant credit (%lld ms)", (long long) (p.now - t_start) / 1000);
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

int
main(void)
{
	test_mstep_more_fairness_and_scale();
	test_wal_pacer_credit_and_scale();
	test_quarantine_mark_queue_saturation();
	free(m);
	return sift_check_summary();
}
