/*
 * core/maint/sched_refresh.h - derived refresh demand, debounce, unsettled-DV and queued-slot update tests for test/unit/core/maint/sched.c.
 */
#include <float.h>

static SiftMaintReq
refresh_req(Oid db, Oid rel, uint64 dirty, double trigger, int delay_ms)
{
	SiftMaintReq r = req(db, rel, SIFT_MK_DERIVED_REFRESH);

	r.part_key.refresh = (SiftRefreshPolicy) {
		.dirty = dirty,
		.trigger = trigger,
		.delay_ms = delay_ms,
	};
	return r;
}

/* Ordered batch (sift_maint_req_merge) vs shared (sift_maint_enqueue) arrivals across threshold, DBL_MAX and delay boundaries */
static void
test_refresh_batch_vs_shared(void)
{
	static const struct
	{
		const char *name;
		int			n;
		SiftRefreshPolicy seq[3];
		int			expect_delay_ms;
		uint32		expect_urgency;
	}			cases[] = {
		{
			"sub_threshold", 2,
			{{4, 10, 1000}, {5, 10, 1000}},
			1000, 1
		},
		{
			"exact_threshold", 2,
			{{4, 10, 1000}, {6, 10, 1000}},
			0, 1000
		},
		{
			"finite_then_dbl_max_reaches", 2,
			{{4, 10, 1000}, {6, DBL_MAX, 1000}},
			0, 1000
		},
		{
			"dbl_max_then_finite_then_dbl_max", 3,
			{{4, DBL_MAX, 1000}, {5, 10, 1000}, {1, DBL_MAX, 1000}},
			0, 1000
		},
		{
			"lower_finite_trigger_wakes", 2,
			{{3, 100, 1000}, {3, 5, 1000}},
			0, 1000
		},
		{
			"earlier_finite_trigger_kept", 2,
			{{4, 5, 1000}, {2, 100, 1000}},
			0, 1000
		},
		{
			"zero_delay_immediate_low_score", 1,
			{{1, 10, 0}},
			0, 1
		},
	};

	for (size_t ci = 0; ci < sizeof(cases) / sizeof(cases[0]); ci++)
	{
		SiftMaintReq batch;
		SiftMaintClaim cb, cs;
		TimestampTz t0 = 1000000;
		uint32		want_score = sift_maint_score(SIFT_TIER_P2, cases[ci].expect_urgency);
		int64		delay_us = (int64) cases[ci].expect_delay_ms * 1000;

		/* Batch path: merge in order then enqueue once */
		fresh(4);
		clock_now = t0;
		batch = refresh_req(7, 10, cases[ci].seq[0].dirty, cases[ci].seq[0].trigger, cases[ci].seq[0].delay_ms);
		for (int k = 1; k < cases[ci].n; k++)
		{
			SiftMaintReq next = refresh_req(7, 10, cases[ci].seq[k].dirty, cases[ci].seq[k].trigger, cases[ci].seq[k].delay_ms);

			sift_maint_req_merge(&batch, &next);
		}
		SIFT_CHECKF(sift_maint_enqueue(m, &host, &batch) == SIFT_ENQ_QUEUED, "%s: batch enqueue", cases[ci].name);
		if (delay_us > 0)
		{
			SIFT_CHECKF(!sift_maint_claim(m, &host, 7, true, &cb), "%s: batch debounced at t0", cases[ci].name);
			clock_now = t0 + delay_us - 1;
			SIFT_CHECKF(!sift_maint_claim(m, &host, 7, true, &cb), "%s: batch debounced at delay-1", cases[ci].name);
			clock_now = t0 + delay_us;
		}
		SIFT_CHECKF(sift_maint_claim(m, &host, 7, true, &cb), "%s: batch claim at expected time", cases[ci].name);
		SIFT_CHECKF(cb.score == want_score, "%s: batch score %u == %u", cases[ci].name, cb.score, want_score);
		SIFT_CHECK(sift_maint_complete(m, &host, &cb, SIFT_MSTEP_DONE));

		/* Shared path: enqueue each arrival directly into shared queue */
		fresh(4);
		clock_now = t0;
		for (int k = 0; k < cases[ci].n; k++)
		{
			SiftMaintReq r = refresh_req(7, 10, cases[ci].seq[k].dirty, cases[ci].seq[k].trigger, cases[ci].seq[k].delay_ms);
			SiftMaintEnq enq_res = sift_maint_enqueue(m, &host, &r);

			SIFT_CHECKF(k == 0 ? enq_res == SIFT_ENQ_QUEUED : (enq_res == SIFT_ENQ_COALESCED || enq_res == SIFT_ENQ_UPGRADED),
						"%s: shared enqueue step %d", cases[ci].name, k);
		}
		if (delay_us > 0)
		{
			SIFT_CHECKF(!sift_maint_claim(m, &host, 7, true, &cs), "%s: shared debounced at t0", cases[ci].name);
			clock_now = t0 + delay_us - 1;
			SIFT_CHECKF(!sift_maint_claim(m, &host, 7, true, &cs), "%s: shared debounced at delay-1", cases[ci].name);
			clock_now = t0 + delay_us;
		}
		SIFT_CHECKF(sift_maint_claim(m, &host, 7, true, &cs), "%s: shared claim at expected time", cases[ci].name);
		SIFT_CHECKF(cs.score == cb.score, "%s: shared score %u == batch %u", cases[ci].name, cs.score, cb.score);
		SIFT_CHECK(sift_maint_complete(m, &host, &cs, SIFT_MSTEP_DONE));
	}

	/* Zero trigger is not preserved across DBL_MAX in merge, while shared arrival with trigger=0 is already ready */
	{
		SiftMaintReq a = refresh_req(7, 13, 5, 0, 1000);
		SiftMaintReq b = refresh_req(7, 13, 5, DBL_MAX, 1000);
		SiftMaintReq merged = a;
		SiftMaintClaim c;

		sift_maint_req_merge(&merged, &b);
		SIFT_CHECKF(merged.part_key.refresh.dirty == 10 && merged.part_key.refresh.trigger == DBL_MAX,
					"zero trigger is not preserved over DBL_MAX");
		fresh(4);
		clock_now = 1000000;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &merged) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now += 1000000;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(c.score == sift_maint_score(SIFT_TIER_P2, 1));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

		/* In shared enqueue, the first arrival (dirty=5 >= trigger=0) is ready immediately and keeps its score */
		fresh(4);
		clock_now = 1000000;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &a) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &b) == SIFT_ENQ_COALESCED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(c.score == sift_maint_score(SIFT_TIER_P2, 1000));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Delay change: batch takes latest delay_ms; backend merge omits not_before while shared enqueue takes max deadline */
	{
		SiftMaintReq p = refresh_req(7, 11, 1, 10, 1000);
		SiftMaintReq q = refresh_req(7, 11, 2, 10, 250);
		SiftMaintClaim c;

		p.not_before = 12345;
		q.not_before = 99999;
		sift_maint_req_merge(&p, &q);
		SIFT_CHECKF(p.not_before == 12345, "sift_maint_req_merge omits not_before");
		SIFT_CHECKF(p.part_key.refresh.delay_ms == 250 && p.part_key.refresh.dirty == 3, "batch merge keeps latest delay and sums dirty");

		fresh(4);
		clock_now = 1000000;
		p.not_before = 0;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &p) == SIFT_ENQ_QUEUED);
		clock_now = 1000000 + 250000 - 1;
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now = 1000000 + 250000;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

		/* Explicit not_before > debounce takes max deadline on fresh enqueue and non-waking coalesce */
		fresh(4);
		clock_now = 1000000;
		p = refresh_req(7, 12, 1, 10, 250);
		p.not_before = clock_now + 800000;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &p) == SIFT_ENQ_QUEUED);
		q = refresh_req(7, 12, 1, 10, 250);
		q.not_before = clock_now + 1200000;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &q) == SIFT_ENQ_COALESCED);
		clock_now = 1000000 + 1200000 - 1;
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now = 1000000 + 1200000;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
}

/* Post-claim reset, reruns across DONE/BUSY/DEFERRED/MORE, tier floor, covered() exclusion, tail-shrink recency and unsettled-DV */
static void
test_refresh_post_claim_and_guards(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	uint32		seq0;

	/* Claim resets dirty=0 and trigger=DBL_MAX while keeping delay_ms; post-claim L0-only arrival debounces on DONE */
	fresh(4);
	clock_now = 1000000;
	r = refresh_req(7, 20, 10, 10, 500);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	/* Derived refresh is always excluded from lock-free covered() */
	seq0 = pg_atomic_read_u32(&m->seq);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(pg_atomic_read_u32(&m->seq) != seq0, "derived refresh bypasses covered()");

	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECKF(m->part_key[c.slot].refresh.dirty == 0 &&
				m->part_key[c.slot].refresh.trigger == DBL_MAX &&
				m->part_key[c.slot].refresh.delay_ms == 500,
				"claim resets dirty/trigger and preserves delay_ms");

	/* Post-claim L0-only update must not inherit pre-claim finite trigger */
	r = refresh_req(7, 20, 10, DBL_MAX, 500);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	clock_now += 500000 - 1;
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	clock_now += 1;
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));

	/* Post-claim arrival with changed delay_ms updates DONE rerun debounce */
	r = refresh_req(7, 20, 3, 10, 200);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	clock_now += 200000 - 1;
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	clock_now += 1;
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));

	/* Zero-policy wake preserves an existing delay_ms on merge */
	{
		SiftRefreshPolicy merged = sift_maint_refresh_merge((SiftRefreshPolicy) {4, DBL_MAX, 500},
															(SiftRefreshPolicy) {0, 0, 0});

		SIFT_CHECKF(merged.delay_ms == 500 && merged.dirty == 4 && merged.trigger == 0,
					"zero-policy wake preserves delay_ms: delay=%d dirty=%llu trigger=%g",
					merged.delay_ms, (unsigned long long) merged.dirty, merged.trigger);
	}

	/* Post-claim finite + DBL_MAX crossing threshold reruns immediately on DONE */
	r = refresh_req(7, 20, 4, 10, 500);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	r = refresh_req(7, 20, 6, DBL_MAX, 500);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECKF(c.score == sift_maint_score(SIFT_TIER_P2, 1000), "post-claim threshold rerun keeps ready score");

	/* Multiple quanta (MORE) keep tier-floor score even when new demand crosses threshold */
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
	r = refresh_req(7, 20, 100, 10, 500);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECKF(c.quanta == 1 && c.score == sift_maint_score(SIFT_TIER_P2, 0),
				"multi-quantum derived refresh preserves tier floor score");
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* BUSY and DEFERRED resist early wake from threshold-crossing derived arrivals */
	for (int d = 0; d < 2; d++)
	{
		int64		wait_us = d ? SIFT_MAINT_DEFER_US : SIFT_MAINT_BUSY_US;

		r = refresh_req(7, 21 + d, 10, 10, 500);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, d ? SIFT_MSTEP_DEFERRED : SIFT_MSTEP_BUSY));
		r = refresh_req(7, 21 + d, 50, 10, 500);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		clock_now += wait_us - 1;
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now += 1;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.failures == 0);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Tail-shrink recency debounces for 60s after SIFT_SKIP_STANDBY_STREAM */
	{
		TimestampTz skip_at;

		r = req(7, 30, SIFT_MK_TAIL_SHRINK);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		sift_maint_note_skip(m, &c, host.self_pid(), SIFT_SKIP_STANDBY_STREAM, 0);
		skip_at = clock_now;
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
		clock_now = skip_at + 10 * USECS_PER_SEC;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		clock_now = skip_at + 60 * USECS_PER_SEC - 1;
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now = skip_at + 60 * USECS_PER_SEC;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Unsettled-DV horizon blocks wake_backoff in both covered() and enqueue_locked() until horizon advances */
	{
		r = req(7, 31, SIFT_MK_COMPACT_PART);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		sift_maint_note_skip(m, &c, host.self_pid(), SIFT_SKIP_UNSETTLED_DV, 0);
		sift_maint_note_unsettled(m, &c, host.self_pid(), 100);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));

		r.wake_backoff = true;
		r.horizon = 100;
		seq0 = pg_atomic_read_u32(&m->seq);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		SIFT_CHECKF(pg_atomic_read_u32(&m->seq) == seq0, "unsettled-DV horizon<=unsettled stays covered()");
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));

		r.horizon = 101;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Collapsing queued part slots into a queued whole-rel slot upgrades tier/score and preserves min enqueued_at / max deadline */
	{
		TimestampTz early_at,
					late_due;

		fresh(4);
		clock_now = 2000000;
		early_at = clock_now;
		late_due = clock_now + 500000;
		/* Part 2 is enqueued first at P1 with earliest enqueued_at and latest deadline; part 1 at P2 is head of rel_head and becomes part 0 first */
		r = req(7, 40, SIFT_MK_COMPACT_L2);
		r.part_id = 2;
		r.tier = SIFT_TIER_P1;
		r.not_before = late_due;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		clock_now += 10000;
		for (uint64 p = 3; p <= SIFT_MAINT_COMPACT_L2_REL_CAP; p++)
		{
			r = req(7, 40, SIFT_MK_COMPACT_L2);
			r.part_id = p;
			SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		}
		r = req(7, 40, SIFT_MK_COMPACT_L2);
		r.part_id = 1;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		/* Overflow cap: part 1 (rel_head) converts to part 0 at P2, then remaining parts (including part 2 at P1) collapse into it */
		r = req(7, 40, SIFT_MK_COMPACT_L2);
		r.part_id = SIFT_MAINT_COMPACT_L2_REL_CAP + 1;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		SIFT_CHECKF(m->nqueued == 1 && m->queued_tier[SIFT_TIER_P1] == 1 && m->queued_tier[SIFT_TIER_P2] == 0,
					"collapse into whole-rel keeps queued_tier balanced");
		clock_now = late_due - 1;
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now = late_due;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECKF(c.part_id == 0 && c.tier == SIFT_TIER_P1 && c.enqueued_at == early_at,
					"collapse preserves upgraded tier and earliest enqueued_at");
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
}
