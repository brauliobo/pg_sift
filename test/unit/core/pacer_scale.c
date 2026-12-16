/*
 * test/unit/core/pacer_scale.c - T4-2: pacer global maintenance RSS budget scales from maintenance_work_mem (no hardcoded 256 MB cap) and the adaptive WAL ceiling applies while idle.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/maint/pacer.c"
#include "test/unit/core/shm/stub_lwlock.h"

int			MaxBackends = 128;
BackendType MyBackendType = B_BG_WORKER;
Oid			MyDatabaseId = InvalidOid;
PgBackendStatus *MyBEEntry = NULL;
int			sift_maintenance_cost_delay = 0;
int			sift_maintenance_naptime = 1000;
int			sift_maintenance_wal_rate = 0;

static Size stub_maint_mem_bytes = (Size) 64 * 1024 * 1024;
static bool stub_paced = true;
static bool stub_streams;
static uint64 stub_replay_lag;
static int	stub_active_workers = 1;
static TimestampTz stub_now = 1000000;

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

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	Size		div = (Size) Max(nparticipants, 1) * (Size) Max(noperators, 1);

	return Max(stub_maint_mem_bytes / div, Min(stub_maint_mem_bytes, SIFT_MEM_MIN_MAINT_BYTES));
}

bool
sift_worker_paced(void)
{
	return stub_paced;
}

int
sift_maint_active_workers(void)
{
	return stub_active_workers;
}

static int	stub_tier = SIFT_TIER_P0;

bool
sift_maint_sync_standby_lag(uint64 *lag)
{
	if (lag != NULL)
		*lag = stub_replay_lag;
	return stub_streams;
}

int
sift_worker_tier(void)
{
	return stub_tier;
}

static void
test_rss_cap_scales_from_maint_work_mem(void)
{
	Size		budget;

	stub_paced = true;

	/* With maintenance_work_mem = 1 GiB and 1 active worker, budget must scale past 256 MiB. */
	stub_maint_mem_bytes = (Size) 1024 * 1024 * 1024;
	stub_active_workers = 1;
	budget = sift_maint_worker_budget_bytes(1, 1);
	SIFT_CHECKF(budget == stub_maint_mem_bytes,
				"1 worker with 1 GiB maintenance_work_mem got %zu B (expected %zu B, not 256 MiB cap)",
				budget, stub_maint_mem_bytes);

	/* With maintenance_work_mem = 2 GiB and 4 active workers, each worker gets 512 MiB (> 256 MiB). */
	stub_maint_mem_bytes = (Size) 2048 * 1024 * 1024;
	stub_active_workers = 4;
	budget = sift_maint_worker_budget_bytes(1, 1);
	SIFT_CHECKF(budget == (Size) 512 * 1024 * 1024,
				"4 workers with 2 GiB maintenance_work_mem got %zu B (expected 512 MiB)", budget);

	/* Small maintenance_work_mem (64 MiB) with 4 workers divides evenly to 16 MiB. */
	stub_maint_mem_bytes = (Size) 64 * 1024 * 1024;
	stub_active_workers = 4;
	budget = sift_maint_worker_budget_bytes(1, 1);
	SIFT_CHECKF(budget == (Size) 16 * 1024 * 1024,
				"4 workers with 64 MiB maintenance_work_mem got %zu B (expected 16 MiB)", budget);
}

static void
test_wal_rate_by_load_and_standby(void)
{
	SiftPacerTelemetry *t = telemetry();
	int			kbps;

	sift_maintenance_wal_rate = 0;
	pg_atomic_write_u64(&t->w.last_sample_ts, (uint64) stub_now);
	pg_atomic_write_u32(&t->w.pacer_mode, SIFT_PACE_FULL);
	pg_atomic_write_u32(&t->w.share_pm, 0);

	kbps = sift_pacer_wal_rate_kbps();
	SIFT_CHECKF(kbps == 8192, "idle WAL rate is 8 MiB/s, got %d KiB/s", kbps);

	/* Synchronous standby halves ceiling; slow sync lag caps P1..P3 to 1 MiB/s but never P0. */
	stub_streams = true;
	stub_tier = SIFT_TIER_P0;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 4096);
	stub_replay_lag = SIFT_STANDBY_SLOW_LAG;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 4096);
	stub_tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_pacer_wal_rate_kbps() == 1024);
	stub_tier = SIFT_TIER_P0;
	stub_replay_lag = 0;
	stub_streams = false;
	sift_maintenance_wal_rate = 2048;
	kbps = sift_pacer_wal_rate_kbps();
	SIFT_CHECKF(kbps == 2048, "explicit sift.maintenance_wal_rate must be honored (got %d)", kbps);

	/* Under MODERATE / THROTTLED load with auto rate (0), WAL rate remains paced (> 0). */
	sift_maintenance_wal_rate = 0;
	pg_atomic_write_u32(&t->w.pacer_mode, SIFT_PACE_MODERATE);
	pg_atomic_write_u32(&t->w.share_pm, 500);
	kbps = sift_pacer_wal_rate_kbps();
	SIFT_CHECKF(kbps > 0, "SIFT_PACE_MODERATE WAL rate must stay paced (> 0), got %d", kbps);

	pg_atomic_write_u32(&t->w.pacer_mode, SIFT_PACE_THROTTLED);
	pg_atomic_write_u32(&t->w.share_pm, 500);
	kbps = sift_pacer_wal_rate_kbps();
	SIFT_CHECKF(kbps > 0, "SIFT_PACE_THROTTLED WAL rate must stay paced (> 0), got %d", kbps);

	/* Heavy per-relation ingest must NOT boost WAL rate while SIFT_PACE_THROTTLED. */
	{
		SiftPacerForeground *fg;
		SiftPacerWorker *w;
		int			boosted;

		MyDatabaseId = 42;
		(void) slot_ptrs(t, 42, true, &fg, &w);
		pg_atomic_write_u64(&w->last_sample_ts, (uint64) stub_now);
		pg_atomic_write_u32(&w->pacer_mode, SIFT_PACE_THROTTLED);
		pg_atomic_write_u32(&w->share_pm, 500);
		sift_pacer_queue_relation(777);
		sift_pacer_note_rel_write(777, (uint64) 64 * 1024 * 1024);
		boosted = sift_pacer_wal_rate_kbps();
		SIFT_CHECKF(boosted == kbps,
					"SIFT_PACE_THROTTLED WAL rate must ignore write boost (got %d vs %d kB/s)",
					boosted, kbps);
		sift_pacer_queue_relation(InvalidOid);
		MyDatabaseId = InvalidOid;
	}
}

int
main(void)
{
	test_rss_cap_scales_from_maint_work_mem();
	test_wal_rate_by_load_and_standby();
	return sift_check_summary();
}
