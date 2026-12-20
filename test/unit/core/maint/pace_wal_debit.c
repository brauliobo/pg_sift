/*
 * test/unit/core/maint/pace_wal_debit.c - the WAL a paced process writes reaches the shared bucket on every exit (core/maint/pace.c): a payment that yields, a payment
 * under a partition lock, the end of a step, the end of a foreground WAL pacing and a parallel helper that detaches or dies on an error each debit it once,
 * though none of them may wait for it.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/maint/pace.c"

#define MIB			(UINT64CONST(1) << 20)
#define RATE_KBPS	1024
#define MIB_US		((uint64) USECS_PER_SEC)	/* 1 MiB at 1024 KiB/s */
#define AHEAD_US	(3600 * (uint64) USECS_PER_SEC)

WalUsage	pgWalUsage;
static SiftMaintShmem *table;
static pg_atomic_uint64 rel_bucket;
static bool paced,
			yielding,
			part_locked;
static int	waits;
static pg_on_exit_callback exit_hook;

SiftMaintShmem *sift_maint_table(void) { return table; }
pg_atomic_uint64 *sift_pacer_wal_bucket(SiftMaintShmem *m) { return &m->wal_next; }
pg_atomic_uint64 *sift_pacer_rel_wal_bucket(SiftMaintShmem *m, Oid rel) { return &rel_bucket; }
int			sift_pacer_wal_rate_kbps(void) { return RATE_KBPS; }
int			sift_pacer_pause_ms(SiftPacerTier tier, Oid rel) { return 0; }
void		sift_pacer_queue_relation(Oid rel) {}
void		sift_pacer_reset_options(void) {}
void		sift_pacer_set_worker_state(int delay, int rate, Oid bucket_rel, Oid qrel) {}
bool		sift_worker_paced(void) { return paced; }
int			sift_worker_tier(void) { return SIFT_TIER_P2; }
bool		sift_part_lock_held(void) { return part_locked; }
bool		sift_maint_async_enabled(void) { return true; }
bool		sift_maint_step_lock_waiter(void) { return false; }
bool		sift_maint_step_cap_yield(void) { return yielding; }
bool		sift_maint_step_active(void) { return true; }
bool		IsInParallelMode(void) { return false; }
void		sift_maint_waiting_pace(bool waiting) {}
void		sift_wait(SiftWait w, long ms) { waits++; }
void		before_shmem_exit(pg_on_exit_callback function, Datum arg) { exit_hook = function; }

/* Each bucket starts an hour ahead, so a debit adds exactly its cost and any wait would be seen */
static uint64
prime(pg_atomic_uint64 *bucket)
{
	instr_time	now;

	INSTR_TIME_SET_CURRENT(now);
	pg_atomic_write_u64(bucket, INSTR_TIME_GET_MICROSEC(now) + AHEAD_US);
	return pg_atomic_read_u64(bucket);
}

static void
write_wal(uint64 bytes)
{
	pgWalUsage.wal_bytes += bytes;
}

static void
test_yielded_payment_debits_its_wal(void)
{
	uint64		before = prime(&table->wal_next);

	paced = true;
	sift_f2_pace_begin();
	write_wal(MIB);
	yielding = true;
	sift_f2_pace_pay();
	sift_f2_pace_reset();
	yielding = paced = false;
	SIFT_CHECKF(pg_atomic_read_u64(&table->wal_next) - before == MIB_US, "a yield debits %llu us of %llu",
				(unsigned long long) (pg_atomic_read_u64(&table->wal_next) - before), (unsigned long long) MIB_US);
}

static void
test_payment_under_a_partition_lock_debits_its_wal(void)
{
	uint64		before = prime(&table->wal_next);

	paced = true;
	sift_f2_pace_begin();
	write_wal(MIB);
	part_locked = true;
	sift_f2_pace_pay();
	part_locked = false;
	sift_f2_pace_reset();
	paced = false;
	SIFT_CHECKF(pg_atomic_read_u64(&table->wal_next) - before == MIB_US, "a payment under a partition lock debits %llu us of %llu",
				(unsigned long long) (pg_atomic_read_u64(&table->wal_next) - before), (unsigned long long) MIB_US);
}

static void
test_end_of_a_step_debits_its_wal(void)
{
	uint64		before = prime(&table->wal_next);

	paced = true;
	sift_f2_pace_begin();
	write_wal(3 * MIB);
	sift_f2_pace_reset();
	paced = false;
	SIFT_CHECKF(pg_atomic_read_u64(&table->wal_next) - before == 3 * MIB_US, "the end of a step debits %llu us of %llu",
				(unsigned long long) (pg_atomic_read_u64(&table->wal_next) - before), (unsigned long long) (3 * MIB_US));
}

static void
test_end_of_foreground_pacing_debits_its_wal(void)
{
	uint64		before = prime(&rel_bucket);

	SIFT_CHECK(sift_f2_pace_fg_enter(RATE_KBPS, 42));
	write_wal(2 * MIB);
	sift_f2_pace_fg_leave();
	SIFT_CHECKF(pg_atomic_read_u64(&rel_bucket) - before == 2 * MIB_US, "the end of foreground pacing debits %llu us of %llu",
				(unsigned long long) (pg_atomic_read_u64(&rel_bucket) - before), (unsigned long long) (2 * MIB_US));
}

static void
attach_helper(void)
{
	SiftParPace p = {.paced = true,.wal_only = true,.tier = SIFT_TIER_P2,.delay = -1,.wal_rate = RATE_KBPS,.bucket_rel = 42};

	sift_f2_pace_attach_parallel(&p);
}

static uint64
debited(uint64 before)
{
	return pg_atomic_read_u64(&rel_bucket) - before;
}

static void
test_helper_debits_its_wal_on_detach(void)
{
	uint64		before = prime(&rel_bucket);

	attach_helper();
	write_wal(MIB);
	yielding = true;
	sift_f2_pace_detach_parallel();
	yielding = false;
	SIFT_CHECKF(debited(before) == MIB_US, "a helper that detaches debits %llu us of %llu", (unsigned long long) debited(before), (unsigned long long) MIB_US);
	if (exit_hook != NULL)
		exit_hook(0, (Datum) 0);
	SIFT_CHECKF(debited(before) == MIB_US, "the exit of a detached helper debits nothing more: %llu us", (unsigned long long) debited(before));
}

static void
test_helper_debits_its_wal_when_an_error_ends_it(void)
{
	uint64		before = prime(&rel_bucket);

	attach_helper();
	write_wal(2 * MIB);
	SIFT_CHECKF(exit_hook != NULL, "an attached helper has an exit hook");
	if (exit_hook != NULL)
		exit_hook(1, (Datum) 0);
	SIFT_CHECKF(debited(before) == 2 * MIB_US, "a helper ended by an error debits %llu us of %llu", (unsigned long long) debited(before), (unsigned long long) (2 * MIB_US));
}

int
main(void)
{
	table = calloc(1, sizeof(SiftMaintShmem));
	test_yielded_payment_debits_its_wal();
	test_payment_under_a_partition_lock_debits_its_wal();
	test_end_of_a_step_debits_its_wal();
	test_end_of_foreground_pacing_debits_its_wal();
	test_helper_debits_its_wal_on_detach();
	test_helper_debits_its_wal_when_an_error_ends_it();
	SIFT_CHECKF(waits == 0, "no exit waits, %d did", waits);
	free(table);
	return sift_check_summary();
}
