/*
 * test/unit/core/tid_lease_shard.c - T4-6: sharded TID leases avoid 4,096-line linear scans and eliminate bucket-wide *floor=0 VM disable across unrelated relations.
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

static Table *tid_table;
static uint64 tid_lease_reads;

static inline uint32
counted_read_u32(volatile pg_atomic_uint32 *p)
{
	if (tid_table != NULL &&
		(const char *) p >= (const char *) tid_table->lease &&
		(const char *) p < (const char *) (tid_table->lease + SIFT_SHM_TID_LEASES))
		tid_lease_reads++;
	return pg_atomic_read_u32(p);
}

#undef pg_atomic_read_u32
#define pg_atomic_read_u32 counted_read_u32

#include "core/shm/lease.c"
#include "core/shm/lease_retired.c"

#include "test/unit/core/shm/stub_lwlock.h"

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

static void
setup_tables(void)
{
	free(lease_table);
	lease_table = NULL;
	lease_tried = false;
	SIFT_CHECK(lease_registry() != NULL);

	free(tid_table);
	tid_table = aligned_alloc(PG_CACHE_LINE_SIZE, TYPEALIGN(PG_CACHE_LINE_SIZE, sizeof(Table)));
	SIFT_CHECK(tid_table != NULL);
	memset(tid_table, 0, sizeof(Table));
}

/* Floor computation must scan only the relation's shard, not all 4,096 cache lines. */
static void
test_sharded_floor_no_4096_scan(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 20001};
	uint64		seq = 0,
				floor = 0;
	int			slot;

	setup_tables();
	MyProcNumber = 3;
	slot = sift_shm_tid_lease_acquire(&loc, &seq);
	SIFT_CHECK(slot >= 0);
	sift_shm_tid_lease_set(slot, 123);

	tid_lease_reads = 0;
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 1000, &floor));
	SIFT_CHECKF(floor == 123, "floor must reflect active lease lo=123 (got %llu)", (unsigned long long) floor);
	SIFT_CHECKF(tid_lease_reads <= 128,
				"sift_shm_tid_lease_floor scanned %llu lease slots (expected <= 128 sharded, not 4096)",
				(unsigned long long) tid_lease_reads);

	sift_shm_tid_lease_release(slot, seq);
	tid_lease_reads = 0;
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 1000, &floor));
	SIFT_CHECKF(floor == 1000, "after release floor must advance to next_vblock=1000 (got %llu)", (unsigned long long) floor);
	SIFT_CHECKF(tid_lease_reads <= 128,
				"empty-shard floor scanned %llu lease slots (expected <= 128)",
				(unsigned long long) tid_lease_reads);
}

/* Unleased fallback on relation A must NOT disable VM (*floor = 0) on unrelated relation B sharing the same hash bucket. */
static void
test_no_bucket_wide_floor_zero(void)
{
	RelFileLocator locA = {.spcOid = 1663, .dbOid = 5, .relNumber = 30001};
	RelFileLocator locB = {.spcOid = 1663, .dbOid = 5, .relNumber = 30002};
	uint32		bucketA = slot_hash(&locA) % SIFT_SHM_TID_UNLEASED;
	uint64		floorA = 999,
				floorB = 999;

	setup_tables();
	while (slot_hash(&locB) % SIFT_SHM_TID_UNLEASED != bucketA)
		locB.relNumber++;
	SIFT_CHECK(!RelFileLocatorEquals(locA, locB));
	SIFT_CHECK((slot_hash(&locA) % SIFT_SHM_TID_UNLEASED) == (slot_hash(&locB) % SIFT_SHM_TID_UNLEASED));

	SIFT_CHECK(sift_shm_tid_unleased(&locA, 1));
	SIFT_CHECK(sift_shm_tid_lease_floor(&locA, 500, &floorA));
	SIFT_CHECK(sift_shm_tid_lease_floor(&locB, 500, &floorB));

	SIFT_CHECKF(floorA == 0, "relation A with active unleased run must hold floor=0 (got %llu)", (unsigned long long) floorA);
	SIFT_CHECKF(floorB == 500,
				"unrelated relation B in the same hash bucket must keep floor=500, not bucket-wide floor=0 (got %llu)",
				(unsigned long long) floorB);

	SIFT_CHECK(sift_shm_tid_unleased(&locA, -1));
	SIFT_CHECK(sift_shm_tid_lease_floor(&locA, 500, &floorA));
	SIFT_CHECKF(floorA == 500, "after unleased run ends, relation A floor must recover to 500 (got %llu)", (unsigned long long) floorA);
}

/* Overflow past 32 active leases in one shard must spill cleanly and still compute exact floor, plus lease slot count scales with MaxBackends. */
static void
test_shard_overflow_and_slot_scaling(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 40001};
	int			slots[40];
	uint64		seqs[40];
	uint64		floor = 0;

	SIFT_CHECK(sift_lease_slot_count(128) == SIFT_LEASE_SLOTS);
	SIFT_CHECK(sift_lease_slot_count(512) > SIFT_LEASE_SLOTS);
	SIFT_CHECK(sift_lease_slot_count(2048) == SIFT_LEASE_SCALE_CAP);

	setup_tables();
	for (int i = 0; i < 40; i++)
	{
		MyProcNumber = i + 1;
		slots[i] = sift_shm_tid_lease_acquire(&loc, &seqs[i]);
		SIFT_CHECK(slots[i] >= 0);
		sift_shm_tid_lease_set(slots[i], (uint64) (500 - i));
	}
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 1000, &floor));
	SIFT_CHECKF(floor == 461, "overflowed shard must still track min lo=461 (got %llu)", (unsigned long long) floor);

	for (int i = 0; i < 40; i++)
	{
		MyProcNumber = i + 1;
		sift_shm_tid_lease_release(slots[i], seqs[i]);
	}
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.overflow[tid_shard_of(&loc)]) == 0);
	tid_lease_reads = 0;
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 1000, &floor));
	SIFT_CHECK(floor == 1000 && tid_lease_reads <= 128);
}

/* VACUUM drops the orphan count it read only while no orphan was noted since: the count of one noted during its sweep stays, so the meta keeps its mark (R2-B4-02) */
static void
test_vm_orphan_clear_race(void)
{
	RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 50001};
	uint32		seen;

	setup_tables();
	SIFT_CHECK(sift_shm_tid_vm_orphan_clear(&loc, 0));
	sift_shm_tid_vm_orphan_note(&loc);
	SIFT_CHECKF(!sift_shm_tid_vm_orphan_clear(&loc, 0), "a count read as 0 dropped an orphan noted after the read");
	seen = sift_shm_tid_vm_orphan_read(&loc);
	sift_shm_tid_vm_orphan_note(&loc);
	SIFT_CHECKF(!sift_shm_tid_vm_orphan_clear(&loc, seen) && sift_shm_tid_vm_orphan_read(&loc) == 2, "an orphan noted during the sweep was dropped");
	seen = sift_shm_tid_vm_orphan_read(&loc);
	SIFT_CHECKF(sift_shm_tid_vm_orphan_clear(&loc, seen) && sift_shm_tid_vm_orphan_read(&loc) == 0, "the count read is not dropped");
}

int
main(void)
{
	test_vm_orphan_clear_race();
	test_sharded_floor_no_4096_scan();
	test_no_bucket_wide_floor_zero();
	test_shard_overflow_and_slot_scaling();
	free(lease_table);
	free(tid_table);
	return sift_check_summary();
}
