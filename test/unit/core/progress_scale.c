/*
 * test/unit/core/progress_scale.c - claim, checkpoint and release all 256 operation slots.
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

TimestampTz
GetCurrentTimestamp(void)
{
	return 123456;
}

static void
test_256_workers_slots(void)
{
	static Frame jobs[PROGRESS_SLOTS + 1];
	ProgressRow row;

	SIFT_CHECK(PROGRESS_SLOTS == 256);
	for (int i = 0; i <= PROGRESS_SLOTS; i++)
	{
		Frame	   *f = &jobs[i];

		f->sample = &f->row.participants[0];
		f->sample->pid = f->row.leader = MyProcPid;
		f->row.rel = 20000 + i;
		claim(f);
		f->sample->done = 10 + i;
		f->sample->bytes = 1024 * (i + 1);
		publish(f, CHECKPOINT_ONLY);
	}
	SIFT_CHECK(jobs[PROGRESS_SLOTS].sample->loss == PROGRESS_SATURATED);
	SIFT_CHECK(pg_atomic_read_u64(&shared->header.data.loss) == 1);
	for (int i = 0; i < PROGRESS_SLOTS; i++)
	{
		Frame	   *f = &jobs[i];

		SIFT_CHECK(f->slot && snapshot(shared, f->slot, &row));
		SIFT_CHECK(row.rel == (Oid) (20000 + i) && row.participants[0].done == (uint64) (10 + i));
		SIFT_CHECK(row.participants[0].bytes == (uint64) (1024 * (i + 1)));
		write_begin(f->slot);
		SIFT_CHECK(!snapshot(shared, f->slot, &row));
		write_end(f->slot);
		publish(f, RETIRE_OPERATION);
		SIFT_CHECK(!snapshot(shared, f->slot, &row));
	}
	SIFT_CHECK(pg_atomic_read_u64(&shared->header.data.loss) == PROGRESS_SLOTS + 1);
	Frame		reuse = {0};

	reuse.sample = &reuse.row.participants[0];
	claim(&reuse);
	SIFT_CHECK(reuse.slot == jobs[0].slot);
	publish(&jobs[0], RETIRE_OPERATION);
	SIFT_CHECK(snapshot(shared, reuse.slot, &row) && same_operation(&row, reuse.row.handle));
	publish(&reuse, RETIRE_OPERATION);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_progress_slots] = PROGRESS_SLOTS;
	test_256_workers_slots();
	return sift_check_summary();
}
