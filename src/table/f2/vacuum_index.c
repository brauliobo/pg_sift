#include "postgres.h"

#include "core/maint/sched.h"
#include "core/scan_types.h"
#include "table/f2/vacuum_index.h"

uint64
sift_tbl_vacuum_tid_limit(uint64 cap, int nindexes)
{
	if (!sift_maint_step_active())
		return UINT64_MAX;
	const uint64 used = sift_maint_step_bytes();
	const uint64 remaining = cap > used ? cap - used : 0;

	return sift_maint_step_spent(cap) ? 0 : remaining / sift_tbl_vacuum_tid_cost(nindexes);
}

void
sift_tbl_vacuum_orphan_batch_init(SiftVacOrphanBatch *batch, uint64 limit)
{
	batch->limit = limit;
	batch->deferred = false;
	if (limit != UINT64_MAX)
		sift_u64set_init(&batch->admitted, limit);
}

/* Every index and repeat probe gets the same answer once a TID has been admitted. */
bool
sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *batch, ItemPointer itemptr)
{
	if (batch->limit == UINT64_MAX)
		return true;
	const uint64 tid = sift_f2_tid(itemptr);
	bool		found;
	const uint64 slot = sift_u64set_probe(&batch->admitted, tid, &found);

	if (found)
		return true;
	if (batch->admitted.n == batch->limit)
	{
		batch->deferred = true;
		return false;
	}
	sift_u64set_put(&batch->admitted, slot, tid);
	return true;
}

void
sift_tbl_vacuum_orphan_batch_free(SiftVacOrphanBatch *batch)
{
	if (batch->limit != UINT64_MAX)
		sift_u64set_free(&batch->admitted);
}
