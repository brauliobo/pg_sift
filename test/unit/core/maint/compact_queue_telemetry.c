/*
 * test/unit/core/maint/compact_queue_telemetry.c - Bounded per-relation compact_l2 queue
 * (Lane M2-E) and truthful skip reasons + monotonic cumulative progress (Lane M2-F).
 */
#include "sched_host.h"

static void
test_compact_l2_rel_cap_and_fairness(void)
{
	SiftMaintClaim c;
	SiftMaintReq r = req(5, 10, SIFT_MK_COMPACT_L2);

	fresh(4);
	/* Up to SIFT_MAINT_COMPACT_L2_REL_CAP distinct partitions stay per-partition. */
	for (uint64 p = 1; p <= SIFT_MAINT_COMPACT_L2_REL_CAP; p++)
	{
		r.part_id = p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == SIFT_MAINT_COMPACT_L2_REL_CAP);
	SIFT_CHECK(m->npart_queued == SIFT_MAINT_COMPACT_L2_REL_CAP);

	/* Exceeding the per-relation cap collapses queued compact_l2 slots into one whole-relation slot. */
	r.part_id = SIFT_MAINT_COMPACT_L2_REL_CAP + 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(m->nqueued == 1, "expected 1 collapsed slot, got %u", m->nqueued);
	SIFT_CHECK(m->npart_queued == 0);
	SIFT_CHECK(m->queued_tier[SIFT_TIER_P2] == 1);

	/* Heavy churn across 500 more partitions coalesces without consuming additional slots. */
	for (uint64 p = SIFT_MAINT_COMPACT_L2_REL_CAP + 2; p <= 500; p++)
	{
		r.part_id = p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	}
	SIFT_CHECK(m->nqueued == 1);

	/* Other relations and higher-tier work are not starved. */
	clock_now += 1000;
	SiftMaintReq r2 = req(5, 11, SIFT_MK_COMPACT_L2);
	for (uint64 p = 1; p <= 4; p++)
	{
		r2.part_id = p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r2) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(enq(5, 12, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->nqueued == 6);

	/* P0 slab flush runs first. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 12 && c.kind == SIFT_MK_SLAB_FLUSH);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Collapsed relation claims with part_id == 0 so all partitions are swept cleanly. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 10 && c.kind == SIFT_MK_COMPACT_L2 && c.part_id == 0);

	/* New compact_l2 while whole-relation slot is running coalesces into rerun without extra slots. */
	r.part_id = 999;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(m->nqueued == 4);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(m->nqueued == 5);
}

static void
test_cumulative_progress_multi_quantum(void)
{
	SiftMaintClaim c;
	SiftMaintRow rows[8];
	SiftMaintStatus st;
	SiftMaintLive live = {.wal_bytes = 512, .object_bytes = 1024, .aux_workers = 0};
	int			n;

	fresh(2);
	SIFT_CHECK(enq(5, 20, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);

	/* Quantum 0: starts at 0 and publishes partial progress before budget yield. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.prior_done == 0 && c.prior_total == 0 && c.prior_bytes_written == 0 && c.quanta == 0);
	sift_maint_progress(m, &c, SIFT_PHASE_WRITE, 2, 5, 4096, &live);
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_BUDGET_EXHAUSTED, 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));

	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].queued);
	SIFT_CHECK(rows[0].done == 2 && rows[0].total == 5 && rows[0].bytes_written == 4096);
	SIFT_CHECK(rows[0].last_skip == SIFT_SKIP_BUDGET_EXHAUSTED);

	/* Quantum 1: claim preserves prior progress; SCAN(0,0) does not reset to 0. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.prior_done == 2 && c.prior_total == 5 && c.prior_bytes_written == 4096 && c.quanta == 1);
	sift_maint_progress(m, &c, SIFT_PHASE_SCAN, 0, 0, 0, &live);
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].done == 2 && rows[0].total == 5 && rows[0].bytes_written == 4096);

	/* Per-quantum progress accumulates monotonically. */
	sift_maint_progress(m, &c, SIFT_PHASE_WRITE, 1, 3, 2048, &live);
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].done == 3 && rows[0].total == 5 && rows[0].bytes_written == 6144);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));

	/* Quantum 2: finishes 5/5 with 9216 bytes; rerun starts fresh at 0. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.prior_done == 3 && c.prior_total == 5 && c.prior_bytes_written == 6144 && c.quanta == 2);
	sift_maint_progress(m, &c, SIFT_PHASE_WRITE, 2, 2, 3072, &live);
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].done == 5 && rows[0].total == 5 && rows[0].bytes_written == 9216);

	SIFT_CHECK(enq(5, 20, SIFT_MK_COMPACT_L2) == SIFT_ENQ_COALESCED);
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_NONE, 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].queued && rows[0].done == 0 && rows[0].total == 0 && rows[0].bytes_written == 0);
}

static void
test_truthful_skip_reasons(void)
{
	SiftMaintClaim c;
	SiftMaintRow rows[8];
	SiftMaintStatus st;
	int			saved_max_derived = sift_max_derived_workers;
	int			n;

	SIFT_CHECK(strcmp(sift_maint_skip_name(SIFT_SKIP_CAP_REACHED), "cap_reached") == 0);
	SIFT_CHECK(strcmp(sift_maint_skip_name(SIFT_SKIP_PAUSED), "paused") == 0);
	SIFT_CHECK(strcmp(sift_maint_skip_name(SIFT_SKIP_BUDGET_EXHAUSTED), "budget_exhausted") == 0);
	SIFT_CHECK(strcmp(sift_maint_skip_name(SIFT_SKIP_ALREADY_CLEAN), "already_clean") == 0);
	SIFT_CHECK(sift_maint_skip_is_transient(SIFT_SKIP_CAP_REACHED));
	SIFT_CHECK(sift_maint_skip_is_transient(SIFT_SKIP_PAUSED));
	SIFT_CHECK(sift_maint_skip_is_transient(SIFT_SKIP_BUDGET_EXHAUSTED));

	fresh(2);
	/* A relation hold names 'paused' as the blocker of its queued work. */
	SIFT_CHECK(enq(5, 30, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, 30, 1));
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].blocker == SIFT_SKIP_PAUSED && rows[0].last_skip == SIFT_SKIP_NONE);
	sift_maint_rel_release(m, &host, 5, 30);

	/* Derived cap = 0 names 'cap_reached' as the blocker of ready derived_refresh work. */
	sift_max_derived_workers = 0;
	SIFT_CHECK(enq(5, 31, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 2);
	bool saw_cap = false;
	for (int i = 0; i < n; i++)
		if (rows[i].rel == 31 && rows[i].blocker == SIFT_SKIP_CAP_REACHED)
			saw_cap = true;
	SIFT_CHECK(saw_cap);
	sift_max_derived_workers = saved_max_derived;

	/* Transient skip with SIFT_MSTEP_FAILED defers cleanly without incrementing failures. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_BUDGET_EXHAUSTED, 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(m->slot[c.slot].failures == 0 && m->slot[c.slot].last_skip == SIFT_SKIP_BUDGET_EXHAUSTED);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_compact_l2_rel_cap_and_fairness();
	test_cumulative_progress_multi_quantum();
	test_truthful_skip_reasons();
	free(m);
	return sift_check_summary();
}

#ifdef SIFT_TESTING
void sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id) { (void) w; (void) part_id; }
#endif
