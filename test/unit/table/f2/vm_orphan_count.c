/*
 * test/unit/table/f2/vm_orphan_count.c - the orphan counts of sift_table (table/f2/vm/orphan_count.c) are kept for each relation of each database: VACUUM of one relation
 * never reads or clears the count of another and drops only the count it read; a table is pending until a VACUUM swept it in this server's life, a full shard drops
 * an entry (whose table is pending again) instead of failing a write, a sweep is recorded only on the entry it read, and nothing fails without the shared area.
 */
#define SIFT_S49_STANDALONE 1
#define ORPHAN_SHARD_CAP 2

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/shm/dhash.c"
#include "table/f2/vm/orphan_count.c"

#include "test/unit/core/shm/stub_lwlock.h"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;
volatile uint32 InterruptHoldoffCount;
Oid			MyDatabaseId = 5;
static int	fake_area;
static void *seg;
static bool no_area;
static bool written;
static RelationData ra = {.rd_id = 50001};
static RelationData rb = {.rd_id = 50002};

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	if (no_area)
		return NULL;
	if (seg == NULL)
		seg = stub_segment(size, init);
	return seg;
}

void
before_shmem_exit(pg_on_exit_callback fn, Datum arg)
{
}

bool
IsInParallelMode(void)
{
	return false;
}

bool
sift_tbl_tid_written(Oid relid)
{
	return written;
}

dsa_area *
dsa_create_ext(int tranche_id, size_t init_segment_size, size_t max_segment_size)
{
	return (dsa_area *) &fake_area;
}

dsa_handle
dsa_get_handle(dsa_area *a)
{
	return 1;
}

dsa_area *
dsa_attach(dsa_handle handle)
{
	return (dsa_area *) &fake_area;
}

void
dsa_pin(dsa_area *a)
{
}

void
dsa_pin_mapping(dsa_area *a)
{
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	return (dsa_pointer) (uintptr_t) calloc(1, size);
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	free((void *) (uintptr_t) dp);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	return (void *) (uintptr_t) dp;
}

static uint32
entries(void)
{
	uint32		n = 0;

	for (uint32 s = 0; s < SIFT_DHASH_SHARDS; s++)
		n += orphan_ctrl->counts.shard[s].entries;
	return n;
}

/* A VACUUM that read seen and swept every vblock */
static bool
swept(Relation rel)
{
	return sift_tbl_vm_orphan_clear(rel, sift_tbl_vm_orphan_read(rel));
}

/* Another relation whose entry falls in the shard of rel */
static Oid
same_shard(Relation rel, Oid after)
{
	OrphanKey	k = orphan_key(RelationGetRelid(rel));

	for (Oid o = after + 1;; o++)
	{
		OrphanKey	other = orphan_key(o);

		if (o != k.rel && dhash_shard_idx(orphan_hash(&other)) == dhash_shard_idx(orphan_hash(&k)))
			return o;
	}
}

/* VACUUM rb reads and clears the count of rb alone: the orphan of ra stays for VACUUM ra; a relation of the same OID in another database has its own count */
static void
test_counts_per_relation(void)
{
	sift_tbl_vm_orphan_note(ra.rd_id);
	SIFT_CHECK(sift_tbl_vm_orphan_read(&rb).orphans == 0 && swept(&rb));
	SIFT_CHECKF(sift_tbl_vm_orphan_read(&ra).orphans == 1, "VACUUM of another relation dropped the orphan of ra");
	MyDatabaseId = 6;
	SIFT_CHECKF(sift_tbl_vm_orphan_read(&ra).orphans == 0, "a relation of another database read the count of ra");
	MyDatabaseId = 5;
	SIFT_CHECK(swept(&ra) && sift_tbl_vm_orphan_read(&ra).orphans == 0);
}

/* A table no VACUUM swept since the start is pending with no orphan counted: the orphans of an abort before a restart or a crash are counted nowhere */
static void
test_pending_until_swept(void)
{
	SiftVmOrphanSeen seen;

	SIFT_CHECKF(sift_vm_orphans_pending(sift_tbl_vm_orphan_read(&rb)) == false, "a swept table with no orphan is pending");
	seen = sift_tbl_vm_orphan_read(&ra);
	SIFT_CHECK(!sift_vm_orphans_pending(seen));
	sift_tbl_vm_orphan_ensure(rb.rd_id + 100);
	seen = sift_tbl_vm_orphan_read(&(RelationData) {.rd_id = rb.rd_id + 100});
	SIFT_CHECKF(sift_vm_orphans_pending(seen) && seen.orphans == 0 && !seen.swept, "a table written in this server's life but never swept is not pending");
}

/* VACUUM drops the orphan count it read only while no orphan was noted since: the count of one noted during its sweep stays, so the meta keeps its mark (R2-B4-02) */
static void
test_clear_only_what_was_read(void)
{
	SiftVmOrphanSeen seen = sift_tbl_vm_orphan_read(&ra);

	sift_tbl_vm_orphan_note_ensured(ra.rd_id);
	SIFT_CHECKF(!sift_tbl_vm_orphan_clear(&ra, seen), "a count read as 0 dropped an orphan noted after the read");
	seen = sift_tbl_vm_orphan_read(&ra);
	SIFT_CHECKF(seen.swept && sift_vm_orphans_pending(seen), "an orphan noted during the sweep is not pending");
	SIFT_CHECKF(sift_tbl_vm_orphan_clear(&ra, seen) && !sift_vm_orphans_pending(sift_tbl_vm_orphan_read(&ra)), "the count read is not dropped");
}

/* A full shard drops an entry to take a new one, never failing the write; the table of the dropped entry is pending again, and a sweep read before the drop is not
 * recorded on the entry made after it, whose orphans noted during the sweep it did not meet */
static void
test_full_shard(void)
{
	OrphanKey	k = orphan_key(ra.rd_id);
	const SiftShmDHashShard *sh = &orphan_ctrl->counts.shard[dhash_shard_idx(orphan_hash(&k))];
	SiftVmOrphanSeen seen = sift_tbl_vm_orphan_read(&ra);
	Oid			o = 60000;
	int			n = 0;

	while (sift_shm_dhash_visit(&orphan_loc, &k, orphan_hash(&k), orphan_nop, NULL) && n++ < 1000)
	{
		o = same_shard(&ra, o);
		sift_tbl_vm_orphan_note(o);
		SIFT_CHECKF(sh->entries <= ORPHAN_SHARD_CAP, "a full shard grew past its cap: %u entries", sh->entries);
	}
	SIFT_CHECKF(n <= 1000, "the entry of ra was never dropped from its full shard");
	sift_tbl_vm_orphan_note_ensured(ra.rd_id);
	SIFT_CHECKF(sift_vm_orphans_pending(sift_tbl_vm_orphan_read(&ra)), "the table of a dropped entry is not pending");
	SIFT_CHECKF(!sift_tbl_vm_orphan_clear(&ra, seen) && !sift_tbl_vm_orphan_read(&ra).swept, "a sweep read before the drop of the entry was recorded on the new one");
}

/* A drop of a table this transaction wrote notes an orphan: a rollback of the prepared drop keeps the table without the rows it staged */
static void
test_drop(void)
{
	SIFT_CHECK(swept(&rb));
	sift_tbl_vm_orphan_dropping(rb.rd_id);
	SIFT_CHECK(!sift_vm_orphans_pending(sift_tbl_vm_orphan_read(&rb)));
	written = true;
	sift_tbl_vm_orphan_dropping(rb.rd_id);
	written = false;
	SIFT_CHECKF(sift_tbl_vm_orphan_read(&rb).orphans == 1, "the drop of a written table noted no orphan");
}

/* With no shared area, a write and a note go on, and every table is pending */
static void
test_no_area(void)
{
	SiftShmDHashLocal kept = orphan_loc;
	OrphanShm  *ctrl = orphan_ctrl;

	no_area = true;
	orphan_ctrl = NULL;
	orphan_loc = (SiftShmDHashLocal) {0};
	sift_tbl_vm_orphan_ensure(ra.rd_id);
	sift_tbl_vm_orphan_note(ra.rd_id);
	sift_tbl_vm_orphan_note_ensured(ra.rd_id);
	SIFT_CHECKF(sift_vm_orphans_pending(sift_tbl_vm_orphan_read(&ra)) && !swept(&ra), "a table is not pending with no shared area");
	no_area = false;
	orphan_ctrl = ctrl;
	orphan_loc = kept;
}

int
main(void)
{
	test_counts_per_relation();
	test_pending_until_swept();
	test_clear_only_what_was_read();
	test_full_shard();
	test_drop();
	test_no_area();
	return sift_check_summary();
}
