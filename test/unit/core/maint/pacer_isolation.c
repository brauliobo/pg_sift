/*
 * test/unit/core/maint/pacer_isolation.c - Verify per-database pacer isolation:
 * foreground latency spike or busy backends in DB A do NOT throttle/defer maintenance on idle DB B.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "port/atomics.h"
#include "test/common/bench.h"

/* A second worker can be made to take the cold pass between the read of the first one and its compare-and-swap */
static const volatile void *race_at;
static int	rival_starts = -1;
static void rival_takes_the_pass(const volatile void *p);

#define pg_atomic_compare_exchange_u64(p, e, d)	(rival_takes_the_pass(p), pg_atomic_compare_exchange_u64(p, e, d))

#include "core/maint/pacer.c"

#undef pg_atomic_compare_exchange_u64
#include "test/unit/core/shm/stub_lwlock.h"

int			MaxBackends = 32;
BackendType MyBackendType = B_BG_WORKER;
Oid			MyDatabaseId = InvalidOid;
static PgBackendStatus be_slots[32];
PgBackendStatus *MyBEEntry = &be_slots[0];
int			sift_maintenance_cost_delay = 0;
int			sift_maintenance_naptime = 1000;
int			sift_maintenance_wal_rate = 0;

static TimestampTz stub_now = 10 * USECS_PER_SEC;
static SiftPacerTier worker_tier;
static uint64 standby_lag;

bool
sift_worker_paced(void)
{
	return true;
}

int
sift_worker_tier(void)
{
	return worker_tier;
}

bool
sift_maint_sync_standby_lag(uint64 *lag_bytes)
{
	if (lag_bytes != NULL)
		*lag_bytes = standby_lag;
	return standby_lag > 0;
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

TimestampTz
GetCurrentTimestamp(void)
{
	return stub_now;
}

static void
set_running_backends(Oid db, int count)
{
	memset(be_slots, 0, sizeof(be_slots));
	for (int i = 0; i < count && i < MaxBackends; i++)
	{
		be_slots[i].st_procpid = 1000 + i;
		be_slots[i].st_backendType = B_BACKEND;
		be_slots[i].st_state = STATE_RUNNING;
		be_slots[i].st_databaseid = db;
	}
}

static void
test_per_db_latency_spike_isolation(void)
{
	const Oid db_a = 16385;
	const Oid db_b = 16386;

	sift_pacer_test_reset();
	set_running_backends(InvalidOid, 0);

	/* Establish normal 1ms baseline then inject 20ms latency spike in DB A. */
	MyDatabaseId = db_a;
	stub_now += USECS_PER_SEC;
	sift_pacer_record_foreground(1000);
	for (int i = 0; i < 40; i++)
	{
		stub_now += 100 * 1000;
		sift_pacer_record_foreground(20000);
	}

	/* Resample within FG_QUIET_US (100ms) of the latest spike sample. */
	stub_now += 50 * 1000;
	MyDatabaseId = db_a;
	SIFT_CHECKF(sift_pacer_defer(SIFT_TIER_P2, 42),
				"busy DB A with foreground latency spike must defer P2");

	/* Idle DB B must NOT be deferred by DB A's latency spike! */
	MyDatabaseId = db_b;
	SIFT_CHECKF(!sift_pacer_defer(SIFT_TIER_P2, 99),
				"idle DB B must NOT be deferred by foreground latency spike in DB A");
}

static void
test_per_db_active_backends_isolation(void)
{
	const Oid db_a = 16385;
	const Oid db_b = 16386;

	sift_pacer_test_reset();
	/* Saturate DB A with 32 running backends; DB B has 0 running backends. */
	set_running_backends(db_a, 32);
	stub_now += USECS_PER_SEC;

	MyDatabaseId = db_a;
	SIFT_CHECKF(sift_pacer_defer(SIFT_TIER_P2, 42),
				"saturated DB A must defer P2");

	MyDatabaseId = db_b;
	SIFT_CHECKF(!sift_pacer_defer(SIFT_TIER_P2, 99),
				"idle DB B must NOT be deferred when DB A has 32 active backends");
}

static void
test_relation_yield_ends_when_foreground_leaves(void)
{
	const Oid rel = 42;

	sift_pacer_test_reset();
	MyDatabaseId = 16385;
	set_running_backends(MyDatabaseId, 1);
	stub_now += USECS_PER_SEC;
	sift_pacer_note_lock_yield(rel);
	SIFT_CHECK(sift_pacer_defer(SIFT_TIER_P2, rel));

	set_running_backends(MyDatabaseId, 0);
	stub_now += SAMPLE_US;
	SIFT_CHECK(!sift_pacer_defer(SIFT_TIER_P2, rel));
}

static void
test_urgent_wal_under_load(void)
{
	sift_pacer_test_reset();
	MyDatabaseId = 16385;
	set_running_backends(InvalidOid, 0);
	stub_now += USECS_PER_SEC;
	sift_pacer_record_foreground(1000);
	stub_now += FG_RECORD_EVERY_US;
	sift_pacer_record_foreground(50000);

	worker_tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 1024);
	standby_lag = SIFT_STANDBY_SLOW_LAG;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 512);
	standby_lag = 0;
	worker_tier = SIFT_TIER_P0;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 4096);
	standby_lag = SIFT_STANDBY_SLOW_LAG;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 2048);
	standby_lag = 0;
	sift_maintenance_wal_rate = 768;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 768);
	sift_maintenance_wal_rate = 0;
}

static void
test_cold_pass_survives_pick_and_step(void)
{
	int picks = 0, starts = 0, control = 0;

	MyDatabaseId = 16385;
	worker_tier = SIFT_TIER_P2;
	set_running_backends(MyDatabaseId, 32);
	for (int path = 0; path < 2; path++)
	{
		sift_pacer_test_reset();
		for (int second = 0; second < 300; second++)
		{
			stub_now += USECS_PER_SEC;
			if (path == 0)
				control += !sift_pacer_defer(SIFT_TIER_P2, 42);
			else if (sift_pacer_cold_ready(MyDatabaseId, SIFT_TIER_P2, InvalidOid))
			{
				picks++;
				starts += !sift_pacer_defer_db(MyDatabaseId, SIFT_TIER_P2, 42);
			}
		}
	}
	fprintf(stderr, "cold control=%d picks=%d starts=%d wal_kbps=%d\n",
			control, picks, starts, sift_pacer_wal_rate_kbps());
	SIFT_CHECK(control >= 1);
	SIFT_CHECK(picks == control);
	SIFT_CHECKF(starts == picks, "cold passes lost before storage=%d", picks - starts);
}

static void
rival_takes_the_pass(const volatile void *p)
{
	if (p == NULL || p != race_at)
		return;
	race_at = NULL;
	rival_starts = !sift_pacer_defer_db(MyDatabaseId, SIFT_TIER_P2, 43);
}

static void
test_two_workers_race_for_one_cold_pass(void)
{
	int			probes = 0,
				starts;

	MyDatabaseId = 16385;
	set_running_backends(MyDatabaseId, 32);
	sift_pacer_test_reset();
	do
	{
		stub_now += USECS_PER_SEC;
		probes++;
	} while (!sift_pacer_cold_ready(MyDatabaseId, SIFT_TIER_P2, InvalidOid) && probes < 300);
	SIFT_CHECKF(probes < 300, "a throttled spell grants a pass, %d probes", probes);
	race_at = &db_slot(telemetry(), MyDatabaseId, false)->w.defer_until;
	starts = !sift_pacer_defer_db(MyDatabaseId, SIFT_TIER_P2, 42);
	SIFT_CHECKF(rival_starts == 1, "the rival took the pass first (%d)", rival_starts);
	SIFT_CHECKF(starts + rival_starts == 1, "one pass starts one step, %d started", starts + rival_starts);
	SIFT_CHECKF(!sift_pacer_cold_ready(MyDatabaseId, SIFT_TIER_P2, InvalidOid), "the pass shows as taken");
	race_at = NULL;
}

int
main(void)
{
	test_per_db_latency_spike_isolation();
	test_per_db_active_backends_isolation();
	test_relation_yield_ends_when_foreground_leaves();
	test_urgent_wal_under_load();
	test_cold_pass_survives_pick_and_step();
	test_two_workers_race_for_one_cold_pass();
	return sift_check_summary();
}
