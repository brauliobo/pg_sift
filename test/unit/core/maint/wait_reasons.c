/*
 * test/unit/core/maint/wait_reasons.c - every queued job the picker passes over names one blocker, and when a deadline lifts it;
 * every claim of a key ends in exactly one outcome.
 */
#include "sched_host.h"

static Oid	throttled_db = InvalidOid;

static bool cold_waits(Oid db) { return db == throttled_db; }

static SiftMaintStep
never_runs(const SiftMaintClaim *c, void *arg)
{
	(*(int *) arg)++;
	return SIFT_MSTEP_DONE;
}

/* The one queued row of rel, after a worker of db found nothing it may take */
static SiftMaintRow
refused_row(const SiftMaintHost *h, Oid db, Oid rel)
{
	SiftMaintRow rows[8], found = {0};
	SiftMaintStatus status;
	int			ran = 0,
				hits = 0,
				n;
	bool		yielded;

	SIFT_CHECK(sift_maint_run(m, h, db, 1, never_runs, &ran, &yielded) == 0 && ran == 0);
	n = sift_maint_snapshot(m, h, rows, &status);
	for (int i = 0; i < n; i++)
		if (rows[i].queued && rows[i].rel == rel)
		{
			found = rows[i];
			hits++;
		}
	SIFT_CHECK(hits == 1);
	return found;
}

static void
check_wait(const char *what, SiftMaintRow row, SiftMaintSkip blocker, TimestampTz until)
{
	SIFT_CHECKF(row.blocker == blocker && row.blocked_until == until, "%s: blocker %s until %lld, want %s until %lld", what,
				sift_maint_skip_name(row.blocker), (long long) row.blocked_until, sift_maint_skip_name(blocker), (long long) until);
}

static void
test_refused_jobs_name_their_wait(void)
{
	SiftMaintHost throttled = host;
	SiftMaintReq debounced = {.db = 5, .rel = 100, .kind = SIFT_MK_DERIVED_REFRESH,
		.tier = SIFT_MAINT_TIER_DEFAULT, .part_key.refresh = {1, 100, 1800000}};
	SiftMaintClaim c;
	int			saved = sift_max_derived_workers;

	throttled.defer_cold = cold_waits;

	fresh(4);
	throttled_db = 5;
	SIFT_CHECK(enq(5, 10, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	check_wait("cold work under a busy foreground", refused_row(&throttled, 5, 10), SIFT_SKIP_PACER_OLTP, 0);
	clock_now += SIFT_MAINT_DEFER_STARVE_US;
	SIFT_CHECK(sift_maint_run(m, &throttled, 5, 1, never_runs, &(int) {0}, &(bool) {false}) == 1);

	fresh(4);
	SIFT_CHECK(enq(5, 10, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
	SIFT_CHECK(enq(5, 10, SIFT_MK_MERGE_PART) == SIFT_ENQ_QUEUED);
	check_wait("a peer holds the relation", refused_row(&host, 5, 10), SIFT_SKIP_PEER, 0);

	fresh(4);
	sift_max_derived_workers = 1;
	SIFT_CHECK(enq(5, 20, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.kind == SIFT_MK_DERIVED_REFRESH);
	SIFT_CHECK(enq(5, 21, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	check_wait("the derived permit is taken", refused_row(&host, 5, 21), SIFT_SKIP_CAP_REACHED, 0);
	sift_max_derived_workers = saved;

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &debounced) == SIFT_ENQ_QUEUED);
	check_wait("a refresh gathers changes", refused_row(&host, 5, 100), SIFT_SKIP_DEBOUNCE, clock_now + 1800 * USECS_PER_SEC);

	fresh(4);
	SIFT_CHECK(enq(5, 30, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));
	check_wait("a step gave way", refused_row(&host, 5, 30), SIFT_SKIP_PEER, clock_now + SIFT_MAINT_BUSY_US);
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, 30, 1));
	clock_now += SIFT_MAINT_BUSY_US;
	check_wait("a foreground VACUUM holds the relation", refused_row(&host, 5, 30), SIFT_SKIP_PAUSED, 0);
	SIFT_CHECKF(refused_row(&host, 5, 30).last_skip == SIFT_SKIP_NONE, "the last outcome is not the current blocker");
}

static SiftMaintStep
checkpoint(const SiftMaintClaim *c, void *arg)
{
	SiftMaintStep *next = arg;

	sift_maint_progress(m, c, SIFT_PHASE_PREAGG, 1, 2, 4096, &(SiftMaintLive) {.wal_bytes = 8192});
	return *next;
}

/* Every claim of a key ends in one outcome: MORE, a busy lock, a deferral, a failure, a reaped worker and a rerun keep claims = outcomes + the claim in flight */
static void
test_claims_end_in_one_outcome(void)
{
	static const SiftMaintStep steps[] = {SIFT_MSTEP_MORE, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_FAILED};
	SiftMaintRow row;
	SiftMaintStatus status;
	SiftMaintClaim c;
	SiftMaintStep next;
	uint32		ended = 0;
	bool		yielded;

	fresh(4);
	SIFT_CHECK(enq(5, 40, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	for (int k = 0; k < lengthof(steps); k++)
	{
		next = steps[k];
		clock_now += 3600 * USECS_PER_SEC;
		SIFT_CHECK(sift_maint_run(m, &host, 5, 1, checkpoint, &next, &yielded) == 1);
	}
	clock_now += 3600 * USECS_PER_SEC;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_release_pid(m, &host, host_pid(), false) == 1);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(enq(5, 40, SIFT_MK_COMPACT_PART) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_snapshot(m, &host, &row, &status) == 1 && !row.queued);
	for (int o = 0; o < SIFT_MAINT_OUTCOMES; o++)
		ended += row.tally.outcome[o];
	SIFT_CHECKF(row.tally.claims == ended + 1, "in flight: claims=%u ended=%u", row.tally.claims, ended);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_snapshot(m, &host, &row, &status) == 1 && row.queued);
	ended = 0;
	for (int o = 0; o < SIFT_MAINT_OUTCOMES; o++)
		ended += row.tally.outcome[o];
	fprintf(stderr, "claims=%u ended=%u more=%u busy=%u deferred=%u failed=%u reaped=%u done=%u coalesced=%u reruns=%u wal=%llu\n",
			row.tally.claims, ended, row.tally.outcome[SIFT_MSTEP_MORE], row.tally.outcome[SIFT_MSTEP_BUSY],
			row.tally.outcome[SIFT_MSTEP_DEFERRED], row.tally.outcome[SIFT_MSTEP_FAILED], row.tally.outcome[SIFT_MAINT_REAPED],
			row.tally.outcome[SIFT_MSTEP_DONE], row.tally.coalesced, row.tally.reruns, (unsigned long long) row.tally.wal_bytes);
	SIFT_CHECK(row.tally.claims == 6 && ended == 6);
	for (int o = 0; o < SIFT_MAINT_OUTCOMES; o++)
		SIFT_CHECKF(row.tally.outcome[o] == (o == SIFT_MSTEP_GONE ? 0 : 1), "one claim ended in outcome %d", o);
	SIFT_CHECK(row.tally.coalesced == 1 && row.tally.reruns == 1 && row.tally.last == SIFT_MSTEP_DONE);
	SIFT_CHECK(row.tally.wal_bytes == 4 * 8192);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_refused_jobs_name_their_wait();
	test_claims_end_in_one_outcome();
	free(m);
	return sift_check_summary();
}

#ifdef SIFT_TESTING
void sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id) { (void) w; (void) part_id; }
#endif
