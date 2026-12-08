/*
 * test/unit/table/f2/vacuum_tids.c - the array of dead row addresses a VACUUM of a sift_table collects before it cleans the indexes (table/f2/vacuum.c): whatever maintenance_work_mem is,
 * the array it grows to is one palloc can make (MaxAllocSize; 2 GB of maintenance_work_mem made it 2 GB and the VACUUM failed with "invalid memory alloc request size").
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "access/transam.h"
#include "utils/rel.h"

#include "table/f2/vacuum_index.c"
#include "table/f2/vacuum.c"

static Size budget;
static uint64 step_cap;
static uint64 step_used;
static bool step_deferred;

struct TidStore
{
	BlockNumber block;
	OffsetNumber offsets[MaxHeapTuplesPerPage];
	int			count;
};

struct SiftVmOrphanPrep
{
	BlockNumber block;
};

TidStore *
TidStoreCreateLocal(size_t max_bytes, bool insert_only)
{
	return palloc0(sizeof(TidStore));
}

void
TidStoreSetBlockOffsets(TidStore *ts, BlockNumber block, OffsetNumber *offsets, int count)
{
	ts->block = block;
	ts->count = count;
	memcpy(ts->offsets, offsets, count * sizeof(*offsets));
}

bool
TidStoreIsMember(TidStore *ts, ItemPointer tid)
{
	for (int i = 0; i < ts->count; i++)
		if (ItemPointerGetBlockNumber(tid) == ts->block && ItemPointerGetOffsetNumber(tid) == ts->offsets[i])
			return true;
	return false;
}

void
TidStoreDestroy(TidStore *ts)
{
	pfree(ts);
}

bool
sift_tbl_vm_orphan_prep_reaped(ItemPointer tid, const SiftVmOrphanPrep *prep)
{
	return prep != NULL && ItemPointerGetBlockNumber(tid) == prep->block;
}

IndexBulkDeleteResult *
index_bulk_delete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *state)
{
	static const struct
	{
		BlockNumber block;
		OffsetNumber offset;
		bool		reaped;
	} probes[] = {
		{7, 1, true},
		{7, 2, true},
		{8, 1, true},
		{8, 2, true},
		{8, 3, false},
	};

	for (int i = 0; i < lengthof(probes); i++)
	{
		ItemPointerData tid;

		ItemPointerSet(&tid, probes[i].block, probes[i].offset);
		SIFT_CHECKF(callback(&tid, state) == probes[i].reaped, "final batch must %s TID (%u,%u)",
					probes[i].reaped ? "reap" : "defer", probes[i].block, probes[i].offset);
	}
	return stats;
}

void
sift_f2_vacuum_progress_phase(int phase)
{
}

void
sift_f2_vacuum_progress_indexes(int nindexes, int processed)
{
}

void
sift_f2_vacuum_progress_dead(uint64 ids, uint64 bytes, uint64 max_bytes, uint32 cycles)
{
}

void
sift_f2_pace_pay(void)
{
}

bool
sift_maint_step_active(void)
{
	return step_cap != 0;
}

uint64
sift_f2_step_budget(void)
{
	return step_cap;
}

uint64
sift_maint_step_bytes(void)
{
	return step_used;
}

bool
sift_maint_step_spent(uint64 cap)
{
	return step_deferred || step_used >= cap;
}

bool
sift_maint_step_can_write_est(uint64 cap, uint64 bytes, bool indivisible)
{
	if (sift_maint_step_spent(cap) || bytes > cap - step_used)
		step_deferred = true;
	return !step_deferred;
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return budget;
}

static void
check_final_batch_orphan_budget(void)
{
	RelationData index = {0};
	Relation	indexes[] = {&index};
	IndexBulkDeleteResult *stats[lengthof(indexes)] = {0};
	uint64		tids[] = {(UINT64CONST(7) << 16) | 1, (UINT64CONST(7) << 16) | 2};
	VacCtx		pending = {.cx = CurrentMemoryContext,.indexes = indexes,.nindexes = lengthof(indexes),
		.stats = stats,.tids = tids,.ntids = lengthof(tids)};
	const SiftVmOrphanPrep prep = {.block = 8};

	step_used = step_cap - 8 * BLCKSZ;
	SIFT_CHECKF(!flush_batch(&pending, &prep), "final batch must report deferred orphans");
	SIFT_CHECK(pending.ntids == 0 && pending.total_dead == lengthof(tids) && pending.batches == 1);
}

int
main(void)
{
	static const uint64 mib[] = {1, 64, 1024, 2047, 2048, 4096, 16384, 1024 * 1024};

	for (int i = 0; i < lengthof(mib); i++)
	{
		uint32		max;

		budget = (Size) (mib[i] << 20);
		max = vc_max_tids(1);
		SIFT_CHECKF((Size) max * sizeof(uint64) <= MaxAllocSize, "%llu MB: %u addresses are %llu bytes, more than palloc makes", (unsigned long long) mib[i], max,
					(unsigned long long) ((Size) max * sizeof(uint64)));
		SIFT_CHECKF(max >= Min(budget / 2 / sizeof(uint64), MaxAllocSize / sizeof(uint64)) && max >= 1024, "%llu MB: %u addresses, the budget holds more", (unsigned long long) mib[i], max);
	}
	step_cap = UINT64CONST(32) << 20;
	SIFT_CHECK(vc_max_tids(1) == 2048);
	SIFT_CHECK(vc_max_tids(4) == 512);
	step_cap *= 2;
	SIFT_CHECK(vc_max_tids(4) == 1024);
	step_used = step_cap - 8 * BLCKSZ;
	SIFT_CHECK(vc_max_tids(1) == 4);
	SIFT_CHECK(vc_max_tids(4) == 1);
	step_used++;
	SIFT_CHECK(vc_max_tids(4) == 0);
	step_used = step_cap + BLCKSZ;
	SIFT_CHECK(vc_max_tids(1) == 0);

	check_final_batch_orphan_budget();

	VacCtx pending = {.nindexes = 4,.ntids = 2};

	step_used = step_cap - 8 * BLCKSZ;
	SIFT_CHECK(!flush_batch(&pending, NULL));
	SIFT_CHECK(pending.ntids == 2 && pending.batches == 0 && step_deferred);

	SiftVacOrphanBatch batch;
	ItemPointerData first, second, excess;

	ItemPointerSet(&first, 8, 1);
	ItemPointerSet(&second, 8, 2);
	ItemPointerSet(&excess, 9, 1);
	sift_tbl_vacuum_orphan_batch_init(&batch, 2);
	SIFT_CHECK(sift_tbl_vacuum_orphan_batch_take(&batch, &first));
	SIFT_CHECK(sift_tbl_vacuum_orphan_batch_take(&batch, &first));
	SIFT_CHECK(sift_tbl_vacuum_orphan_batch_take(&batch, &second));
	SIFT_CHECK(!batch.deferred);
	SIFT_CHECK(!sift_tbl_vacuum_orphan_batch_take(&batch, &excess));
	SIFT_CHECK(batch.deferred);
	SIFT_CHECK(sift_tbl_vacuum_orphan_batch_take(&batch, &first));
	sift_tbl_vacuum_orphan_batch_free(&batch);
	return sift_check_summary();
}
