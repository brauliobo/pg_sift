#ifdef SIFT_TESTING
#include "core/catname.h"
#include "table/dispatch.h"
#include "access/table.h"
#include "storage/procarray.h"

PG_FUNCTION_INFO_V1(sift_test_delta_maintenance);

Datum
sift_test_delta_maintenance(PG_FUNCTION_ARGS)
{
	Relation	rel = table_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareRowExclusiveLock);
	SiftManifestRead mr;
	FullTransactionId horizon = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel));
	int64		bytes = 0;

	sift_tbl_require(rel);
	mr = sift_manifest_read_range(rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		SiftPartitionEntry *e = &mr.entries[i];

		if (PG_GETARG_BOOL(1))
			bytes += sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon).bytes_written;
		else
		{
			Trail		t;
			int			np;
			SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
			uint64	   *live = sift_col_delta_sorted_gens(parts, np);
			SiftXidHorizonCache hc;
			SiftColDeltaHorizon hz = {.ctx = &hc,.status = sift_col_delta_horizon_status};
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift delta classification");
			MemoryContext outer;
			SiftColDeltaPass *pass;

			if (!trail_open(&t, rel, e, NULL))
				continue;
			sift_xid_horizon_init(&hc, horizon);
			outer = MemoryContextSwitchTo(cx);
			pass = sift_col_delta_pass_begin(live, np, live, np, &hz, UINT32_MAX);
			for (int j = 0; j < t.npages; j++)
			{
				RecIter		it = trail_iter(&t, j);

				while (rec_next(&it))
					(void) sift_col_delta_pass_class(pass, it.rec, it.seq, &(bool) {false}, &(FullTransactionId) {0});
			}
			bytes = Max(bytes, MemoryContextMemAllocated(cx, true));
			sift_col_delta_pass_end(pass);
			MemoryContextSwitchTo(outer);
			MemoryContextDelete(cx);
			trail_free(&t);
		}
	}
	table_close(rel, ShareRowExclusiveLock);
	PG_RETURN_INT64(bytes);
}
#endif
