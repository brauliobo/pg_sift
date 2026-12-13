/*
 * test/unit/table/f2/vm_orphan_unfit.c - the visibility map pass of a sift_table (table/f2/vm/vm.c) clears the mark of the orphan addresses only once it judged every vblock one may hide
 * in: a part whose inserter is not settled makes its span unfit, the sweep of the orphans never meets it, and the pass is not complete (R2-B4-02). Neither is it when a vblock past the
 * end the plan read was handed out during the pass, by the slot of the leases or, where the slot has no chunk, by the meta.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "table/f2/vm/vm.c"
#include "table/f2/vm/orphan.c"
#include "vm_plan_leases.h"

static Size mock_maint_budget = (Size) 4ULL * 1024 * 1024 * 1024;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return mock_maint_budget;
}

bool
sift_tbl_vm_active(Relation rel)
{
	return true;
}

static uint64 meta_next_after = 100;
static int	meta_reads;

/* The plan reads the meta first: next_vblock is 100 then, meta_next_after once the pass ends */
SiftColMetaPageData
sift_col_meta_read(Relation rel)
{
	return (SiftColMetaPageData) {.next_vblock = meta_reads++ == 0 ? 100 : meta_next_after};
}

SiftVmOrphanSeen
sift_tbl_vm_orphan_read(Relation rel)
{
	return (SiftVmOrphanSeen) {.orphans = 1,.swept = true,.made = 1};
}

SiftF2Store *
sift_f2_store_open(Relation rel)
{
	return NULL;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

static SiftPartitionEntry entry = {.part_id = 1,.l0_slab_blk = InvalidBlockNumber,.pend_del_blk = InvalidBlockNumber};
static bool no_parts;
static bool locked;

bool
sift_part_lock_acquire(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode, bool nowait)
{
	SIFT_CHECK(!locked && part_id == entry.part_id && kind == SIFT_PART_CHANGE && mode == ShareLock);
	locked = true;
	return true;
}

void
sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode)
{
	SIFT_CHECK(locked && part_id == entry.part_id && kind == SIFT_PART_CHANGE && mode == ShareLock);
	locked = false;
}

bool
sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out)
{
	SIFT_CHECK(locked && part_id == entry.part_id);
	*out = entry;
	return true;
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	return (SiftManifestRead) {.entries = &entry,.n = 1};
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *e, int *np)
{
	SiftPartDesc *d = palloc0(sizeof(SiftPartDesc));

	SIFT_CHECK(locked);
	d->tid_min = (uint64) 10 << 16;
	d->tid_max = (uint64) 20 << 16;
	d->dv_blk = InvalidBlockNumber;
	d->flags = SIFT_PART_FLAG_UNFROZEN;
	d->max_xid = FullTransactionIdFromEpochAndXid(0, 50);
	*np = no_parts ? 0 : 1;
	return d;
}

void
sift_part_tail_read(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	SIFT_CHECK(locked);
	memset(out, 0, sizeof(*out));
	out->tail_blk = InvalidBlockNumber;
	out->l0_head = entry->l0_slab_blk;
	out->pd_head = entry->pend_del_blk;
	out->col_delta = sift_col_delta_anchor_none();
}

bool
sift_vm_col_delta_newest(Relation rel, const SiftPartitionEntry *e, FullTransactionId *newest)
{
	*newest = InvalidFullTransactionId;
	return true;
}

uint32
sift_dv_refresh_desc(Relation rel, SiftPartDesc *d)
{
	return 0;
}

static uint64 cursor = 100;

uint64
sift_lease_vblock_cursor(const RelFileLocator *loc)
{
	return cursor;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 100);
}

void
vacuum_delay_point(bool is_analyze)
{
}

typedef struct LeaseCase
{
	uint64		cursor;			/* of the slot at the end of the pass */
	uint64		meta_next;		/* next_vblock of the meta at the end of the pass */
	bool		complete;
} LeaseCase;

/* A pass over no part, the plan made with the slot and the meta at vblock 100 */
static void
check_leased_past_limit(Relation rel)
{
	static const LeaseCase cases[] = {
		{100, 100, true}, {101, 101, false}, {UINT64_MAX, 100, true}, {UINT64_MAX, 101, false},
	};
	SiftVmOrphanSeen orphans;

	no_parts = true;
	for (size_t i = 0; i < lengthof(cases); i++)
	{
		SiftVmOrphanPrep *prep;

		meta_reads = 0;
		meta_next_after = cases[i].meta_next;
		cursor = cases[i].cursor;
		prep = sift_tbl_vm_orphan_prep(rel, FullTransactionIdFromEpochAndXid(0, 10), &orphans);
		SIFT_CHECKF(sift_tbl_vm_orphan_prep_complete(prep) == cases[i].complete, "slot cursor %llu, meta next_vblock %llu after a plan to 100: complete %d, want %d",
					(unsigned long long) cases[i].cursor, (unsigned long long) cases[i].meta_next, sift_tbl_vm_orphan_prep_complete(prep), cases[i].complete);
		sift_tbl_vm_orphan_prep_free(prep);
	}
	cursor = 100;
}

int
main(void)
{
	RelationData rel = {.rd_id = 12345};
	SiftVmOrphanSeen orphans = {0};
	SiftVmOrphanPrep *prep;

	for (int empty = 0; empty < 2; empty++)
	{
		no_parts = empty;
		prep = sift_tbl_vm_orphan_prep(&rel, FullTransactionIdFromEpochAndXid(0, 10), &orphans);
		SIFT_CHECKF(prep != NULL && sift_tbl_vm_orphan_prep_complete(prep) == (bool) empty, "a pass over %s is %s", empty ? "no part" : "a part whose inserter is not settled",
					sift_tbl_vm_orphan_prep_complete(prep) ? "complete" : "not complete");
		sift_tbl_vm_orphan_prep_free(prep);
	}
	check_leased_past_limit(&rel);
	SIFT_CHECK(!locked);
	return sift_check_summary();
}
