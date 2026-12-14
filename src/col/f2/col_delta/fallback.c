/*
 * col/f2/col_delta/fallback.c - the records of a sift_col index that its chain had no room for (SIFT_COL_DELTA_MAX_PAGES): each becomes what track_changes stages without a chain, a
 * tombstone of the entry at the old address and a new entry for the heap tuple at the new one, under the (sub)transaction, the command and the subtransaction of the record.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/f2.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/l0/stage_int.h"
#include "table/f2/tbl.h"

/* The new heap address a record of an index carries (SIFT_CD_ATT_TID_REMAP) */
static uint64
record_new_tid(Relation index, const uint8 *rec)
{
	SiftColDeltaEntryHdr h;
	const uint8 *p = rec + sizeof(h),
			   *end;
	SiftColDeltaPatch patch;
	bool		found = false;

	memcpy(&h, rec, sizeof(h));
	end = rec + h.rec_bytes;
	for (int c = 0; c < h.ncols && !found; c++)
	{
		p = sift_col_delta_decode_col(p, end, &patch);
		SIFT_INVARIANT(p != NULL, "invalid staged column delta record of index \"%s\"", RelationGetRelationName(index));
		found = patch.attnum == SIFT_CD_ATT_TID_REMAP;
	}
	SIFT_INVARIANT(found, "a staged column delta record of index \"%s\" names its new address", RelationGetRelationName(index));
	return (uint64) patch.val.i;
}

static void
restore_rows(Relation index, SiftTxnStage *st, const SiftColDeltaStage *cd, const int *ord, int lo, int hi)
{
	SiftF2Rel  *f = sift_f2_rel(index);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	IndexInfo  *info = BuildIndexInfo(index);
	EState	   *estate = CreateExecutorState();
	ExprContext *econtext = GetPerTupleExprContext(estate);
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	SiftCell   *cells = palloc(sizeof(SiftCell) * Max(f->ncols, 1));

	econtext->ecxt_scantuple = slot;
	while (cd == NULL || lo < hi)
	{
		uint64		new_tid, old_tid = 0;
		SiftStageBy by;
		ItemPointerData old_ip,
					new_ip;
		Datum		values[INDEX_MAX_KEYS];
		bool		isnull[INDEX_MAX_KEYS];
		uint8		old_key[SIFT_BOUND_BYTES];
		bool		fetched;

		CHECK_FOR_INTERRUPTS();
		if (cd == NULL)
		{
			if (!sift_stage_pop_update(st, &new_tid, &by))
				break;
		}
		else
		{
			const SiftStageColDelta *it = &cd->items[ord[lo++]];
			SiftColDeltaEntryHdr h;

			if (!it->rec)
				continue;
			memcpy(&h, it->rec, sizeof(h));
			by = (SiftStageBy) {.xid = h.xmin,.cid = h.cid,.sub = it->subxid};
			old_tid = sift_col_delta_hdr_tid(&h);
			new_tid = record_new_tid(index, it->rec);
		}
		sift_tbl_tid_unpack(&new_ip, new_tid);
		fetched = table_tuple_fetch_row_version(heap, &new_ip, SnapshotAny, slot);
		SIFT_INVARIANT(fetched, "the new version of a row the transaction updated is in the heap of \"%s\"", RelationGetRelationName(index));
		FormIndexDatum(info, slot, estate, values, isnull);
		sift_f2_stage_row(index, values, isnull, &new_ip, by);
		if (cd)
		{
			sift_tbl_tid_unpack(&old_ip, old_tid);
			sift_f2_key_of(sift_col_rel(index), f, cells, &old_ip, values, isnull, old_key);
			sift_stage_delete(st, old_key, old_tid, by);
		}
		ExecClearTuple(slot);
		ResetExprContext(econtext);
	}
	pfree(cells);
	ExecDropSingleTupleTableSlot(slot);
	FreeExecutorState(estate);
	table_close(heap, AccessShareLock);
}

void
sift_cdi_restore_updates(Relation index, SiftTxnStage *st)
{
	restore_rows(index, st, NULL, NULL, 0, 0);
}

void
sift_cdi_fallback(Relation index, const SiftColDeltaStage *cd, const int *ord, int lo, int hi)
{
	restore_rows(index, sift_stage_get(index, &sift_f2_rel(index)->spec), cd, ord, lo, hi);
}
