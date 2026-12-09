/*
 * test/unit/core/progress_scale.c - T4-18a: progress table supports >= 256 concurrent workers cleanly with lockless per-slot atomics.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/progress.c"
#include "test/unit/core/shm/stub_lwlock.h"

int			sift_test_mutant;
int			MyProcPid = 1000;
Oid			MyDatabaseId = 5;
BackendType MyBackendType = B_BG_WORKER;

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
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

void
sift_subxact_callback(SubXactCallback callback, void *arg)
{
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return TopSubTransactionId;
}

TimestampTz
GetCurrentTimestamp(void)
{
	return 123456;
}

SiftMetaPeek
sift_meta_peek_format(Relation rel)
{
	return (SiftMetaPeek) {0};
}

const SiftInspectOps *
sift_meta_inspect_ops(SiftMetaPeek peek, bool table)
{
	return NULL;
}

static void
test_256_workers_slots(void)
{
	ProgressSlot *claimed[256];
	int			claimed_n = 0;

	SIFT_CHECKF(PROGRESS_SLOTS >= 256,
				"PROGRESS_SLOTS must be >= 256 (SIFT_MAINT_MAX_WORKERS), got %d", PROGRESS_SLOTS);

	for (int w = 0; w < 256; w++)
	{
		RelationData rel = {.rd_id = (Oid) (20000 + w)};

		MyProcPid = 10000 + w;
		mine = NULL;
		if (sift_progress_begin(&rel, SIFT_JOB_MERGE))
		{
			sift_progress_phase(&rel, "scan");
			sift_progress_step(10 + w, (uint64) (1024 * (w + 1)));
			claimed[claimed_n++] = mine;
		}
	}
	SIFT_CHECKF(claimed_n == 256,
				"all 256 workers must obtain progress slots cleanly (got %d)", claimed_n);

	/* Verify every claimed slot is distinct and release all 256. */
	for (int i = 0; i < claimed_n; i++)
	{
		for (int j = i + 1; j < claimed_n; j++)
			SIFT_CHECK(claimed[i] != claimed[j]);
		mine = claimed[i];
		sift_progress_end(true);
	}

	/* Verify slots are free again and can be reclaimed cleanly. */
	{
		RelationData rel = {.rd_id = 30000};

		MyProcPid = 20000;
		mine = NULL;
		SIFT_CHECK(sift_progress_begin(&rel, SIFT_JOB_VACUUM));
		sift_progress_end(true);
	}
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_progress_slots] = PROGRESS_SLOTS;
	test_256_workers_slots();
	return sift_check_summary();
}
