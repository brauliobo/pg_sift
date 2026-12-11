/*
 * test/unit/core/shm/budget_lock_storm.c - Verify zero sift_dsm_list() calls on ledger_take()
 * and shared admission for fixed DSM and cache reservations.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <sched.h>

#include "access/xact.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "test/common/bench.h"

#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "test/unit/core/shm/stub_lwlock.h"

volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

static void *dsm_segs[8];
static char dsm_names[8][SIFT_DSM_NAME_LEN];
static int ndsm_segs;
static uint64 dsm_list_calls;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	for (int i = 0; i < ndsm_segs; i++)
		if (strcmp(dsm_names[i], name) == 0)
			return dsm_segs[i];
	SIFT_CHECK(ndsm_segs < (int) lengthof(dsm_segs));
	dsm_segs[ndsm_segs] = stub_segment(size, init);
	strlcpy(dsm_names[ndsm_segs], name, sizeof(dsm_names[ndsm_segs]));
	return dsm_segs[ndsm_segs++];
}

void *
sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area)
{
	return sift_dsm_try(name, size, init);
}

bool
sift_dsm_list(int i, char name[SIFT_DSM_NAME_LEN], uint64 *size)
{
	dsm_list_calls++;
	if (i >= 1024)
		return false;
	name[0] = '\0';
	*size = 0;
	return true;
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
}

int
sift_xact_callback(XactCallback callback, void *arg)
{
	return 0;
}

static void
test_zero_dsm_list_in_ledger_take(void)
{
	sift_shared_cache_kb = 1024;	/* 1 MiB */

	/* Prime ledger creation */
	SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 65536));
	sift_shm_release_shared(SIFT_SHM_MANIFEST, 65536);

	dsm_list_calls = 0;
	for (int i = 0; i < 64; i++)
	{
		SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 65536));
		sift_shm_release_shared(SIFT_SHM_MANIFEST, 65536);
	}
	/* Also test refusal path (which previously ran sync_fixed_rings twice = 2048 calls) */
	for (int i = 0; i < 33; i++)
		SIFT_CHECK(!sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 2 * 1024 * 1024));

	SIFT_CHECKF(dsm_list_calls == 0,
				"ledger_take() called sift_dsm_list() %llu times (expected 0)",
				(unsigned long long) dsm_list_calls);
}

static void
test_fixed_dsm_accounting(void)
{
	SiftShmPoolStat st;
	SiftShmPressure pressure;
	int			segs_before = ndsm_segs;

	sift_shared_cache_kb = 1024;	/* 1 MiB */
	SIFT_CHECK(sift_shm_fixed_pool("sift_col_dict_ring_5") == SIFT_SHM_COL_DICT);
	SIFT_CHECK(sift_shm_fixed_pool("sift_col_dict_ring") == SIFT_SHM_COL_DICT);
	SIFT_CHECK(sift_shm_fixed_pool("sift_col_leaf_stats_7") == SIFT_SHM_COL_LEAF);
	SIFT_CHECK(sift_shm_fixed_pool("sift_col_leaf_stats") == SIFT_SHM_COL_LEAF);
	SIFT_CHECK(sift_shm_fixed_pool("sift_shm_ledger") == SIFT_SHM_NPOOL);
	SIFT_CHECK(sift_shm_fixed_pool("sift_maint") == SIFT_SHM_NPOOL);

	sift_shm_budget_prepare();
	SIFT_CHECK(sift_shm_reserve_locked(SIFT_SHM_COL_DICT, 400 * 1024, NULL));
	SIFT_CHECK(sift_shm_reserve_locked(SIFT_SHM_COL_LEAF, 160 * 1024, NULL));
	SIFT_CHECK(!sift_shm_reserve_locked(SIFT_SHM_COL_DICT, sift_shm_pool_bytes(SIFT_SHM_COL_DICT), &pressure));
	SIFT_CHECK(pressure.pool == SIFT_SHM_COL_DICT && pressure.bytes == 400 * 1024);
	SIFT_CHECK(sift_shm_pool_used(SIFT_SHM_COL_DICT) == 400 * 1024);
	SIFT_CHECK(sift_shm_pool_used(SIFT_SHM_COL_LEAF) == 160 * 1024);
	SIFT_CHECK(sift_shm_total_bytes() == 560 * 1024);

	SIFT_CHECK(!sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 500 * 1024));
	SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 256 * 1024));
	sift_shm_release_shared(SIFT_SHM_MANIFEST, 256 * 1024);

	SIFT_CHECK(sift_shm_release_locked(SIFT_SHM_COL_DICT, 400 * 1024));
	SIFT_CHECK(sift_shm_release_locked(SIFT_SHM_COL_LEAF, 160 * 1024));
	sift_shm_pool_stat(SIFT_SHM_COL_DICT, &st);
	SIFT_CHECK(st.used_bytes == 0 && st.peak_bytes == 400 * 1024);
	SIFT_CHECK(sift_shm_total_bytes() == 0);
	SIFT_CHECK(dsm_list_calls == 0);
	SIFT_CHECK(ndsm_segs == segs_before);
}

typedef struct AdmissionRace
{
	SiftShmPoolId pool;
	pg_atomic_uint32 ready;
	pg_atomic_uint32 tried;
	pg_atomic_uint32 admitted;
} AdmissionRace;

static void
admission_race(void *arg, int worker)
{
	AdmissionRace *race = arg;
	Size		bytes = sift_shm_pool_bytes(race->pool) / 2 + 1;
	bool		admitted;

	pg_atomic_fetch_add_u32(&race->ready, 1);
	while (pg_atomic_read_u32(&race->ready) != 2)
		sched_yield();
	admitted = worker == 0 ? sift_shm_reserve_locked(race->pool, bytes, NULL) : sift_shm_reserve_shared(race->pool, bytes);
	pg_atomic_fetch_add_u32(&race->tried, 1);
	while (pg_atomic_read_u32(&race->tried) != 2)
		sched_yield();
	if (admitted)
	{
		pg_atomic_fetch_add_u32(&race->admitted, 1);
		sift_shm_release_shared(race->pool, bytes);
	}
}

static void
test_concurrent_admission(void)
{
	for (int pool = 0; pool < SIFT_SHM_NPOOL; pool++)
	{
		AdmissionRace race = {.pool = pool};
		SiftShmPoolStat st;

		pg_atomic_init_u32(&race.ready, 0);
		pg_atomic_init_u32(&race.tried, 0);
		pg_atomic_init_u32(&race.admitted, 0);
		unit_run_workers(2, admission_race, &race);
		sift_shm_pool_stat(pool, &st);
		SIFT_CHECK(pg_atomic_read_u32(&race.admitted) == 1);
		SIFT_CHECK(st.used_bytes == 0 && st.peak_bytes <= st.limit_bytes);
	}
	SIFT_CHECK(sift_shm_total_bytes() == 0);
}

int
main(void)
{
	test_zero_dsm_list_in_ledger_take();
	test_fixed_dsm_accounting();
	test_concurrent_admission();
	return sift_check_summary();
}
