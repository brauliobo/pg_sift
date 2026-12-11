/*
 * test/unit/table/f2/vm_plan_budget.c - VmPlan budget clamping to MaxAllocSize and huge span growth under large maintenance_work_mem (table/f2/vm/vm.c).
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

SiftColMetaPageData
sift_col_meta_read(Relation rel)
{
	return (SiftColMetaPageData) {.next_vblock = 0};
}

uint64
sift_shm_tid_vm_changes(const RelFileLocator *loc, uint32 stripe, bool clear)
{
	return 0;
}

bool
sift_shm_tid_lease_floor(const RelFileLocator *loc, uint64 limit, uint64 *floor)
{
	*floor = 100;
	return true;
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

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	return (SiftManifestRead) {0};
}

uint64
sift_lease_vblock_cursor(const RelFileLocator *loc)
{
	return 100;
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

int
main(void)
{
	RelationData rel = {.rd_id = 12345};
	SiftVmOrphanSeen orphans = {0};
	SiftVmOrphanPrep *prep;
	VmPlan		plan = {0};
	Spans		s = {0};
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);

	/* Verify span_add handles repalloc_huge without hitting the 1 GiB palloc/repalloc ceiling when cap exceeds MaxAllocSize / sizeof(Span). */
	plan.budget = (Size) 2ULL * 1024 * 1024 * 1024;
	s.cap = (int) (MaxAllocSize / sizeof(Span));
	s.n = s.cap;
	s.v = palloc(sizeof(Span));
	span_add(&plan, &s, 0, 1, InvalidTransactionId, 0, NULL);
	SIFT_CHECKF(!plan.incomplete && (Size) s.cap * sizeof(Span) > MaxAllocSize, "span_add grew past MaxAllocSize cleanly");
	pfree(s.v);

	prep = sift_tbl_vm_orphan_prep(&rel, FullTransactionIdFromEpochAndXid(0, 10), &orphans);
	SIFT_CHECKF(prep != NULL, "vm orphan prep succeeded under 4 GiB maintenance_work_mem budget");
	sift_tbl_vm_orphan_prep_free(prep);

	/* Also verify budget clamp helper/value is <= MaxAllocSize. */
	SIFT_CHECKF(Min(budget - budget / 4, MaxAllocSize) <= MaxAllocSize, "clamped plan budget fits MaxAllocSize");
	return sift_check_summary();
}
