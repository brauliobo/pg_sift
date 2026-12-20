/*
 * test/unit/core/maint/sched_fair.c - the launcher keeps no database waiting for ever: with one worker slot and a database whose P0 and P1
 * work never runs out, a queued request of another database gets a worker within a bound counted in launcher reservations.
 */
#include "core/maint/sched_host.h"

/* One launcher round with one worker slot: the hot database refills its P0 and P1 work, a kick starts one worker, which runs one step and leaves */
static Oid
launcher_round(Oid hot, uint64 *rng)
{
	SiftMaintClaim c;
	Oid			db;

	(void) enq(hot, 1 + sift_splitmix_next(rng) % 3, SIFT_MK_SLAB_FLUSH);
	(void) enq(hot, 4, SIFT_MK_COMPACT_PART);
	clock_now += (TimestampTz) m->naptime_ms * 1000;
	if (sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED)
		return InvalidOid;
	db = m->worker[spawned.worker].db;
	SIFT_CHECK(sift_maint_worker_started(m, spawned, db, 4242, 1));
	if (sift_maint_claim(m, &host, db, true, &c))
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	sift_maint_worker_exit(m, spawned.worker, 4242);
	return db;
}

/* A database whose P0 and P1 work never runs out holds the one worker slot, yet each queued compact_l2 of another database runs within
 * SIFT_MAINT_STARVED_NAPS rounds of aging plus SIFT_MAINT_FAIR_EVERY spawns for every database that waits with it */
static void
test_hot_db_bounded_wait(void)
{
	enum {HOT = 5, ROUNDS = 200, MAX_COLD = 4};

	for (uint64 seed = 1; seed <= 64; seed++)
	{
		uint64		rng = seed;
		int			ncold = 1 + (int) (sift_splitmix_next(&rng) % MAX_COLD), queued_at[MAX_COLD], ran_at[MAX_COLD];
		int			bound = SIFT_MAINT_STARVED_NAPS + SIFT_MAINT_FAIR_EVERY * ncold;

		fresh(1);
		for (int k = 0; k < ncold; k++)
		{
			queued_at[k] = (int) (sift_splitmix_next(&rng) % 8);
			ran_at[k] = -1;
		}
		for (int r = 0; r < ROUNDS; r++)
		{
			Oid			db;

			for (int k = 0; k < ncold; k++)
				if (queued_at[k] == r)
					SIFT_CHECK(enq(HOT + 1 + k, 1, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
			db = launcher_round(HOT, &rng);
			if (db > HOT && ran_at[db - HOT - 1] < 0)
				ran_at[db - HOT - 1] = r;
		}
		for (int k = 0; k < ncold; k++)
			SIFT_CHECKF(ran_at[k] >= 0 && ran_at[k] - queued_at[k] <= bound,
						"seed %llu: the compact_l2 of database %d of %d waited %d rounds, bound %d",
						(unsigned long long) seed, k + 1, ncold, ran_at[k] < 0 ? ROUNDS : ran_at[k] - queued_at[k], bound);
	}
}

static SiftMaintReq
derived_req(Oid db, Oid rel, uint64 dirty, double trigger)
{
	SiftMaintReq r = req(db, rel, SIFT_MK_DERIVED_REFRESH);

	r.part_key.refresh.dirty = dirty;
	r.part_key.refresh.trigger = trigger;
	r.part_key.refresh.delay_ms = 0;
	return r;
}

/*
 * Queue 7 eligible aged derived jobs behind a multi-quantum continuation; after the
 * continuation completes a quantum (including a cap-yield returning MORE), the next
 * claim must select an eligible higher-priority sibling job (zero starvation) and
 * serve all 7 siblings in bounded order.
 */
static void
test_derived_continuation_yield_fairness(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	SiftMaintRow rows[16];
	SiftMaintStatus st;
	SiftMaintLive live = {.wal_bytes = 128, .object_bytes = 256, .aux_workers = 0};
	bool		served[7] = {false};
	int			n, served_n = 0;

	fresh(1);
	clock_now = 1000000;
	r = derived_req(5, 100, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);

	/* Claim the heavy continuation first and queue 7 sibling derived jobs behind it. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	for (int k = 0; k < 7; k++)
	{
		clock_now += 1000;
		r = derived_req(5, 200 + k, 100, 10);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}

	/* Complete the continuation quantum via productive cap-yield (MORE). */
	sift_maint_progress(m, &c, SIFT_PHASE_PLAN, 0, 0, 0, &live);
	sift_maint_progress(m, &c, SIFT_PHASE_PREAGG, 1, 4, 2048, &live);
	sift_maint_progress(m, &c, SIFT_PHASE_FINISH, 1, 4, 2048, &live);
	sift_maint_progress(m, &c, SIFT_PHASE_PUBLISH, 1, 4, 2048, &live);
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_CAP_REACHED, 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));

	/* Verify continuation committed progress and recorded cap_reached while queued. */
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 8);
	bool		found_cont = false;

	for (int i = 0; i < n; i++)
		if (rows[i].rel == 100)
		{
			found_cont = true;
			SIFT_CHECK(rows[i].queued && rows[i].done == 1 && rows[i].total == 4 &&
					   rows[i].bytes_written == 2048 && rows[i].last_skip == SIFT_SKIP_CAP_REACHED);
		}
	SIFT_CHECK(found_cont);

	/* Next claim MUST select an eligible older sibling (not rel 100). */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECKF(c.rel >= 200 && c.rel < 207, "expected aged sibling claim after cap-yield, got rel=%u", c.rel);
	served[c.rel - 200] = true;
	served_n++;
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Drain remaining siblings + continuation within bounded claims (no starvation). */
	int			cont_turns = 0;

	for (int step = 0; step < 16 && served_n < 7; step++)
	{
		clock_now += 1000;
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
		if (c.rel == 100)
		{
			/* Fresh claim clears stale last_skip from prior cap-yield. */
			n = sift_maint_snapshot(m, &host, rows, &st);
			for (int i = 0; i < n; i++)
				if (rows[i].rel == 100)
					SIFT_CHECK(!rows[i].queued && rows[i].last_skip == SIFT_SKIP_NONE);
			cont_turns++;
			sift_maint_progress(m, &c, SIFT_PHASE_PREAGG, 1, 3, 1024, &live);
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
		}
		else
		{
			SIFT_CHECK(c.rel >= 200 && c.rel < 207 && !served[c.rel - 200]);
			served[c.rel - 200] = true;
			served_n++;
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
		}
	}
	SIFT_CHECKF(served_n == 7, "all 7 sibling derived jobs must be served (got %d)", served_n);
	SIFT_CHECKF(cont_turns <= 3, "continuation must not starve siblings (cont_turns=%d)", cont_turns);
}

/*
 * Aborted (BUSY/DEFERRED/FAILED) claims must NOT accumulate into committed slot progress,
 * fresh claims must clear stale last_skip, and distinct phase names must resolve cleanly.
 */
static void
test_committed_progress_and_phases(void)
{
	SiftMaintClaim c;
	SiftMaintRow rows[4];
	SiftMaintStatus st;
	SiftMaintLive live = {.wal_bytes = 64, .object_bytes = 128, .aux_workers = 0};
	int			n;

	SIFT_CHECK(strcmp(sift_maint_phase_name(SIFT_PHASE_PLAN), "plan") == 0);
	SIFT_CHECK(strcmp(sift_maint_phase_name(SIFT_PHASE_SCAN), "scan") == 0);
	SIFT_CHECK(strcmp(sift_maint_phase_name(SIFT_PHASE_FINISH), "finish") == 0);
	SIFT_CHECK(strcmp(sift_maint_phase_name(SIFT_PHASE_PUBLISH), "publish") == 0);

	fresh(2);
	clock_now = 1000000;
	SIFT_CHECK(enq(5, 300, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);

	/* Claim 1: commits 1/4 (1024 B). */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	sift_maint_progress(m, &c, SIFT_PHASE_PREAGG, 1, 4, 1024, &live);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));

	/* Claim 2: attempts 2 more (2048 B) then aborts as BUSY -> committed progress stays 1/4 (1024 B). */
	clock_now += 1000;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.prior_done == 1 && c.prior_total == 4 && c.prior_bytes_written == 1024);
	sift_maint_progress(m, &c, SIFT_PHASE_PREAGG, 2, 3, 2048, &live);
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_LOCK_BUSY, 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));

	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && rows[0].queued);
	SIFT_CHECKF(rows[0].done == 1 && rows[0].total == 4 && rows[0].bytes_written == 1024,
				"aborted BUSY claim must not inflate committed progress (got %llu/%llu, %llu B)",
				(unsigned long long) rows[0].done, (unsigned long long) rows[0].total,
				(unsigned long long) rows[0].bytes_written);
	SIFT_CHECK(rows[0].last_skip == SIFT_SKIP_LOCK_BUSY);

	/* Claim 3: fresh claim clears stale last_skip and starts from committed 1/4 (1024 B). */
	clock_now += SIFT_MAINT_BUSY_US + 1000;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.prior_done == 1 && c.prior_total == 4 && c.prior_bytes_written == 1024);
	n = sift_maint_snapshot(m, &host, rows, &st);
	SIFT_CHECK(n == 1 && !rows[0].queued && rows[0].last_skip == SIFT_SKIP_NONE);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

/*
 * P0-1: Delayed P0 (not_before > now) and idle worker slots must NOT trigger p0_starving()
 * or disable fast-slot borrowing; once P0 is genuinely due and all slots are busy, p0_starving()
 * triggers immediately and borrowing stops.
 */
static void
test_delayed_p0_and_borrowing(void)
{
	SiftMaintClaim c1, c2;
	SiftMaintTicket t1, t2;
	SiftMaintReq r;

	fresh(2);
	clock_now = 1000000;
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(sift_maint_worker_started(m, t1, 5, 5001, 1));
	t2 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_worker_started(m, t2, 5, 5002, 2));

	/* Enqueue delayed P0 (not_before = now + 5s), 1 heavy derived rebuild, and 1 fast-incr derived job. */
	r = req(5, 10, SIFT_MK_SLAB_FLUSH);
	r.not_before = clock_now + 5 * USECS_PER_SEC;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r = derived_req(5, 100, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);

	/* Delayed P0 must not count as due P0 demand or disable fast-slot borrowing. */
	SIFT_CHECK(!sift_maint_has_due_p0(m, InvalidOid, clock_now));
	SIFT_CHECK(sift_maint_can_borrow_fast(m, 2, clock_now));
	SIFT_CHECK(!sift_maint_p0_starving(m, clock_now));

	/* Claim heavy derived rebuild on worker 1 (total > 1 -> rebuild class); worker 2 is idle -> borrowing still allowed, p0_starving false. */
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c1) && c1.rel == 100);
	{
		SiftMaintLive live = {.wal_bytes = 64, .object_bytes = 128};

		sift_maint_progress(m, &c1, SIFT_PHASE_PREAGG, 1, 4, 2048, &live);
	}
	SIFT_CHECK(!sift_maint_p0_starving(m, clock_now));

	/* A sibling derived job waits for the only derived permit; the idle slot serves other work while P0 is delayed. */
	r = derived_req(5, 101, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r = req(5, 200, SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c2) && c2.rel == 200);
	SIFT_CHECK(!sift_maint_p0_starving(m, clock_now));

	/* Advance to P0 deadline: now P0 is genuinely due and both slots are busy (nclaimed == 2). */
	clock_now += 5 * USECS_PER_SEC;
	SIFT_CHECK(sift_maint_has_due_p0(m, InvalidOid, clock_now));
	SIFT_CHECK(!sift_maint_can_borrow_fast(m, 2, clock_now));
	SIFT_CHECK(sift_maint_p0_starving(m, clock_now));

	/* Completing one claim frees a slot (nclaimed == 1 < 2, worker 2 idle): no longer starving! */
	SIFT_CHECK(sift_maint_complete(m, &host, &c2, SIFT_MSTEP_DONE));
	SIFT_CHECK(!sift_maint_p0_starving(m, clock_now));
	SIFT_CHECK(sift_maint_complete(m, &host, &c1, SIFT_MSTEP_DONE));
}

/*
 * P0-2: Equivalent urgent (wake_backoff=true) compaction requests must preserve an unsettled_dv
 * backoff deadline; only genuine input or visibility horizon change allows early retry.
 */
static void
test_unsettled_dv_backoff_preserved(void)
{
	SiftMaintClaim c;
	SiftMaintReq r = req(5, 50, SIFT_MK_COMPACT_PART);

	fresh(2);
	clock_now = 1000000;
	r.tier = SIFT_TIER_P0;
	r.urgency = 16;
	r.wake_backoff = true;
	r.horizon = 100;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	sift_maint_note_skip(m, &c, host_pid(), SIFT_SKIP_UNSETTLED_DV, 0);
	sift_maint_note_unsettled(m, &c, host_pid(), 100);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));

	/* 1,000 equivalent urgent requests must all coalesce and leave not_before intact. */
	for (int k = 0; k < 1000; k++)
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c));

	/* Advancing visibility horizon allows immediate early retry. */
	r.horizon = 101;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

/*
 * P0-3 & P0-4: Blocked cold dispatch produces 0 self/peer wakes; positive downsizing
 * rejects excess starts, blocks excess claims, and deterministically retires excess workers.
 */
static void
test_dynamic_no_spin_and_downsize(void)
{
	SiftMaintTicket t[4];
	SiftMaintClaim c;

	fresh(2);
	clock_now = 1000000;
	t[0] = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(sift_maint_worker_started(m, t[0], 5, 6001, 1));
	t[1] = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_worker_started(m, t[1], 5, 6002, 2));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));

	/* With 1 cold slot occupied (maxw=2, reserve=1), dispatch on db 5 must not wake anyone. */
	woken = 0;
	SIFT_CHECK(sift_maint_kick_but(m, &host, 5) == SIFT_KICK_NONE);
	SIFT_CHECK(woken == 0);
	SIFT_CHECK(sift_maint_kick(m, &host) == SIFT_KICK_NONE);
	SIFT_CHECK(woken == 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Positive downsizing 4 -> 2: excess reservation rejected, excess workers retire deterministically. */
	fresh(4);
	for (int i = 0; i < 4; i++)
	{
		t[i] = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
		SIFT_CHECK(t[i].worker >= 0);
	}
	for (int i = 0; i < 3; i++)
		SIFT_CHECK(sift_maint_worker_started(m, t[i], 5, 7000 + i, i + 1));
	sift_maint_set_limits(m, 2, m->naptime_ms);
	/* 4th starting worker sees taken (4) > maxw (2) -> rejected & slot freed (active becomes 3). */
	SIFT_CHECK(!sift_maint_worker_started(m, t[3], 5, 7003, 4));
	SIFT_CHECK(pg_atomic_read_u32(&m->active_workers) == 3);
	/* One of the 3 running workers retires -> active becomes 2; remaining 2 stay. */
	SIFT_CHECK(sift_maint_worker_retire_excess(m, t[2].worker, 7002));
	SIFT_CHECK(pg_atomic_read_u32(&m->active_workers) == 2);
	SIFT_CHECK(!sift_maint_worker_retire_excess(m, t[1].worker, 7001));
	SIFT_CHECK(!sift_maint_worker_retire_excess(m, t[0].worker, 7000));
}

static uint8
snapshot_pool_for(Oid rel)
{
	SiftMaintRow rows[16];
	SiftMaintStatus st;
	int			n = sift_maint_snapshot(m, &host, rows, &st);

	for (int i = 0; i < n; i++)
		if (rows[i].rel == rel && !rows[i].queued)
			return rows[i].live.pool;
	return 0xFF;
}

static uint8
run_reuse_claim_pool(bool set_prior_progress, bool use_bytes, bool due_p0)
{
	SiftMaintTicket t1, t2;
	SiftMaintClaim c1, c2, c3;
	SiftMaintReq r;
	SiftMaintLive live = {.wal_bytes = 64, .object_bytes = 128};
	uint8		pool;

	fresh(3);
	clock_now = 1000000;
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(t1.worker >= 0 && t1.pool == SIFT_MPOOL_HEAVY);
	SIFT_CHECK(sift_maint_worker_started(m, t1, 5, 5001, 1));
	t2 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(t2.worker >= 0 && t2.pool == SIFT_MPOOL_HEAVY);
	SIFT_CHECK(sift_maint_worker_started(m, t2, 5, 5002, 2));

	SIFT_CHECK(enq(5, 100, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c1) && c1.rel == 100);
	SIFT_CHECK(enq(5, 101, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c2) && c2.rel == 101);

	if (set_prior_progress)
	{
		if (use_bytes)
			sift_maint_progress(m, &c2, SIFT_PHASE_SCAN, 1, 1, SIFT_MAINT_DERIVED_INCR_BYTES, &live);
		else
			sift_maint_progress(m, &c2, SIFT_PHASE_SCAN, 1, 4, 2048, &live);
	}

	/* Completing c1 swaps live[1] into live[0] and vacates live[1]. */
	SIFT_CHECK(sift_maint_complete(m, &host, &c1, SIFT_MSTEP_DONE));

	if (due_p0)
	{
		SiftMaintReq p0 = req(6, 999, SIFT_MK_SLAB_FLUSH);

		SIFT_CHECK(sift_maint_enqueue(m, &host, &p0) == SIFT_ENQ_QUEUED);
	}

	r = derived_req(5, 200, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c3) && c3.rel == 200);
	pool = snapshot_pool_for(200);

	SIFT_CHECK(sift_maint_complete(m, &host, &c3, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_complete(m, &host, &c2, SIFT_MSTEP_DONE));
	return pool;
}

static void
test_claim_pool_ignores_vacated_live_slot(void)
{
	SiftMaintTicket t1;
	SiftMaintClaim c1, c2;
	SiftMaintReq r;
	SiftMaintLive live = {.wal_bytes = 64, .object_bytes = 128};

	/* Two-worker swap-remove: vacated live[1] must not poison next incremental derived claim. */
	SIFT_CHECK(run_reuse_claim_pool(false, false, false) == SIFT_MPOOL_FAST);
	SIFT_CHECK(run_reuse_claim_pool(true, false, false) == SIFT_MPOOL_FAST);
	SIFT_CHECK(run_reuse_claim_pool(true, true, false) == SIFT_MPOOL_FAST);
	SIFT_CHECK(run_reuse_claim_pool(false, false, true) == SIFT_MPOOL_HEAVY);
	SIFT_CHECK(run_reuse_claim_pool(true, false, true) == SIFT_MPOOL_HEAVY);

	/* Single-worker sequential reuse of vacated live[0]. */
	fresh(2);
	clock_now = 1000000;
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(t1.worker >= 0 && t1.pool == SIFT_MPOOL_HEAVY);
	SIFT_CHECK(sift_maint_worker_started(m, t1, 5, 5001, 1));

	r = derived_req(5, 100, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c1) && c1.rel == 100);
	sift_maint_progress(m, &c1, SIFT_PHASE_PREAGG, 1, 4, 2048, &live);
	SIFT_CHECK(sift_maint_complete(m, &host, &c1, SIFT_MSTEP_DONE));

	r = derived_req(5, 200, 100, 10);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c2) && c2.rel == 200);
	SIFT_CHECK(snapshot_pool_for(200) == SIFT_MPOOL_FAST);

	/* Multi-quantum continuation (quanta > 0) stays classified as HEAVY. */
	SIFT_CHECK(sift_maint_complete(m, &host, &c2, SIFT_MSTEP_MORE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c2) && c2.rel == 200 && c2.quanta == 1);
	SIFT_CHECK(snapshot_pool_for(200) == SIFT_MPOOL_HEAVY);
	SIFT_CHECK(sift_maint_complete(m, &host, &c2, SIFT_MSTEP_DONE));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_hot_db_bounded_wait();
	test_derived_continuation_yield_fairness();
	test_committed_progress_and_phases();
	test_delayed_p0_and_borrowing();
	test_unsettled_dv_backoff_preserved();
	test_dynamic_no_spin_and_downsize();
	test_claim_pool_ignores_vacated_live_slot();
	free(m);
	return sift_check_summary();
}

#ifdef SIFT_TESTING
void sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id) { (void) w; (void) part_id; }
#endif
