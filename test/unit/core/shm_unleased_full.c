/*
 * test/unit/core/shm_unleased_full.c - the unleased-run table of the TID leases keeps one empty entry: a full table spills to the overflow count and every
 * insert, probe and delete ends (P0-1).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "port/atomics.h"
#include "core/shm/manifest_int.h"
#include "core/shm/lease.c"
#include "core/shm/lease_retired.c"

#include "test/unit/core/shm/stub_lwlock.h"

static Table *tid_table;
sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

Table *
sift_shm_registry(void)
{
	return tid_table;
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
}

void
sift_xact_track_file(const RelFileLocator *loc)
{
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
}

TimestampTz
GetCurrentTimestamp(void)
{
	static TimestampTz ts = 1000;

	return ++ts;
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

static RelFileLocator
rel(uint32 n)
{
	return (RelFileLocator) {.spcOid = 1663, .dbOid = 5, .relNumber = 60000 + n};
}

static uint32
table_used(void)
{
	uint32		used = 0;

	for (int i = 0; i < SIFT_UNLEASED_CAP; i++)
		used += lease_table->tid_idx.unleased[i].count != 0;
	return used;
}

/* Filling every entry spills the rest to the overflow count, leaves one empty, and deleting all of them ends with an empty table */
static void
test_full_table_spills_and_drains(void)
{
	const uint32 n = SIFT_UNLEASED_CAP + 16;

	for (uint32 i = 0; i < n; i++)
	{
		RelFileLocator loc = rel(i);

		SIFT_CHECK(sift_shm_tid_unleased(&loc, 1));
	}
	SIFT_CHECKF(table_used() == SIFT_UNLEASED_CAP - 1, "the table holds %u entries, not CAP - 1", table_used());
	SIFT_CHECK(lease_table->tid_idx.unleased_used == SIFT_UNLEASED_CAP - 1);
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.unleased_overflow) == n - (SIFT_UNLEASED_CAP - 1));
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.unleased_total) == n);
	for (uint32 i = 0; i < n; i++)
	{
		RelFileLocator loc = rel(i);

		SIFT_CHECK(sift_shm_tid_unleased(&loc, -1));
	}
	SIFT_CHECKF(table_used() == 0, "%u entries left after every run ended", table_used());
	SIFT_CHECK(lease_table->tid_idx.unleased_used == 0);
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.unleased_overflow) == 0);
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.unleased_total) == 0);
}

/* Deleting from a full table in reverse order keeps every remaining entry reachable by its probe */
static void
test_delete_keeps_probes(void)
{
	for (uint32 i = 0; i < SIFT_UNLEASED_CAP - 1; i++)
	{
		RelFileLocator loc = rel(i);

		SIFT_CHECK(sift_shm_tid_unleased(&loc, 2));
	}
	for (uint32 i = SIFT_UNLEASED_CAP - 1; i-- > 0;)
	{
		RelFileLocator loc = rel(i);
		uint32		p;

		SIFT_CHECK(sift_shm_tid_unleased(&loc, -2));
		for (uint32 j = 0; j < i; j += 97)
		{
			RelFileLocator other = rel(j);

			SIFT_CHECKF(unleased_probe(lease_table->tid_idx.unleased, &other, &p), "entry %u lost after deleting %u", j, i);
		}
	}
	SIFT_CHECK(table_used() == 0 && lease_table->tid_idx.unleased_used == 0);
}

int
main(void)
{
	tid_table = aligned_alloc(PG_CACHE_LINE_SIZE, TYPEALIGN(PG_CACHE_LINE_SIZE, sizeof(Table)));
	memset(tid_table, 0, sizeof(Table));
	SIFT_CHECK(lease_registry() != NULL);
	test_full_table_spills_and_drains();
	test_delete_keeps_probes();
	free(lease_table);
	free(tid_table);
	return sift_check_summary();
}
