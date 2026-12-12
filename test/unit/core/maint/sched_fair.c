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

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_hot_db_bounded_wait();
	free(m);
	return sift_check_summary();
}
