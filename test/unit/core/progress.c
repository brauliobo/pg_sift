/*
 * test/unit/core/progress.c - the slot of sift.progress a backend takes for a maintenance job (core/progress.c): given back when the subtransaction that began the job aborts (a job run under
 * a SAVEPOINT or an EXCEPTION block that fails), kept when a subtransaction inside the job aborts or the one that began it commits, given back with the transaction; the clock is read outside the
 * spinlock of the slots.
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
int			MyProcPid = 4242;
Oid			MyDatabaseId = 5;
BackendType MyBackendType = B_BACKEND;

static SubTransactionId current_subid = TopSubTransactionId;
static pg_on_exit_callback exit_cb;
static XactCallback xact_cb;
static SubXactCallback subxact_cb;

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
	exit_cb = function;
}

Oid
GetUserId(void)
{
	return 11;
}

Oid
GetSessionUserId(void)
{
	return 11;
}

int
sift_xact_callback(XactCallback callback, void *arg)
{
	xact_cb = callback;
	return 0;
}

void
sift_subxact_callback(SubXactCallback callback, void *arg)
{
	subxact_cb = callback;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return current_subid;
}

TimestampTz
GetCurrentTimestamp(void)
{
	if (active && active->slot)
		SIFT_CHECKF(SpinLockFree(&active->slot->data.lock), "the clock is read outside the slot lock");
	return 1;
}

static void
subxact(SubXactEvent event, SubTransactionId sub, SubTransactionId parent)
{
	if (subxact_cb != NULL)
		subxact_cb(event, sub, parent, NULL);
}

static int
slots_held(void)
{
	int			n = 0;

	for (int i = 0; i < PROGRESS_SLOTS; i++)
		n += shared->slots[i].data.row.handle.generation != 0;
	return n;
}

static FormData_pg_class index_class;
static RelationData index_rel = {.rd_id = 16384, .rd_rel = &index_class};

/* A job begun in subtransaction 2 that aborts: the slot is given back, and the next job of the transaction takes one */
static void
test_subxact_abort_frees_slot(void)
{
	current_subid = 2;
	SIFT_CHECKF(sift_progress_begin(&index_rel, SIFT_JOB_MERGE), "the job takes a slot");
	subxact(SUBXACT_EVENT_ABORT_SUB, 2, TopSubTransactionId);
	SIFT_CHECKF(slots_held() == 0 && active == NULL, "the job of a subtransaction that aborted holds its slot until the transaction ends (%d held)", slots_held());
	current_subid = TopSubTransactionId;
	SIFT_CHECKF(sift_progress_begin(&index_rel, SIFT_JOB_MERGE), "the next job of the transaction takes a slot");
	sift_progress_end(true);
}

/* A subtransaction inside the job (an attach of a table, a check of its own) that aborts, or the one that began the job committing into its parent, keeps the slot; the abort of the parent gives it back */
static void
test_subxact_keeps_slot(void)
{
	current_subid = 3;
	SIFT_CHECKF(sift_progress_begin(&index_rel, SIFT_JOB_VACUUM), "the job takes a slot");
	subxact(SUBXACT_EVENT_ABORT_SUB, 4, 3);
	SIFT_CHECKF(slots_held() == 1, "a subtransaction inside the job that aborted took the slot of the job");
	subxact(SUBXACT_EVENT_COMMIT_SUB, 3, 2);
	SIFT_CHECKF(slots_held() == 1, "the subtransaction that began the job committed and the slot went");
	subxact(SUBXACT_EVENT_ABORT_SUB, 2, TopSubTransactionId);
	SIFT_CHECKF(slots_held() == 0, "the abort of the subtransaction the job went to keeps the slot");
	current_subid = TopSubTransactionId;
	SIFT_CHECKF(sift_progress_begin(&index_rel, SIFT_JOB_VACUUM), "the job takes a slot");
	xact_cb(XACT_EVENT_ABORT, NULL);
	SIFT_CHECKF(slots_held() == 0, "the abort of the transaction gives the slot back");
}

static void
test_progress_slots_boundary(void)
{
	current_subid = TopSubTransactionId;
	sift_limit_eff[SIFT_LIM_progress_slots] = 2;
	sift_progress_begin(&index_rel, SIFT_JOB_MERGE);
	uint64		parent = active->row.handle.generation;

	sift_progress_begin(&index_rel, SIFT_JOB_MERGE);
	SIFT_CHECKF(slots_held() == 2 && active->row.parent == parent, "two nested jobs admitted at_limit");
	sift_progress_begin(&index_rel, SIFT_JOB_MERGE);
	SIFT_CHECKF(active->slot == NULL && active->sample->loss == PROGRESS_SATURATED, "slot 3 stays local over_limit");
	sift_progress_end(true);
	sift_progress_end(true);
	SIFT_CHECK(slots_held() == 1 && active->row.handle.generation == parent);
	sift_progress_end(true);
	SIFT_CHECK(slots_held() == 0 && last.count == 3);
	sift_limit_eff[SIFT_LIM_progress_slots] = PROGRESS_SLOTS;
}

static void
test_nesting_limit(void)
{
	for (int i = 0; i < PROGRESS_DEPTH + 2; i++)
		sift_progress_begin(&index_rel, SIFT_JOB_REWRITE);
	SIFT_CHECK(active == NULL && slots_held() == PROGRESS_DEPTH);
	for (int i = 0; i < PROGRESS_DEPTH + 2; i++)
		sift_progress_end(true);
	SIFT_CHECK(depth == 0 && slots_held() == 0 && last.truncated);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_progress_slots] = PROGRESS_SLOTS;
	test_subxact_abort_frees_slot();
	test_subxact_keeps_slot();
	test_progress_slots_boundary();
	test_nesting_limit();
	sift_progress_begin(&index_rel, SIFT_JOB_VACUUM);
	exit_cb(0, 0);
	SIFT_CHECK(slots_held() == 0);
	return sift_check_summary();
}
