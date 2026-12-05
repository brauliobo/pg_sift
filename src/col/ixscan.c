/*
 * col/ixscan.c - the rows of a btree, index only where PostgreSQL would read them so (ixscan.h).
 */
#include "postgres.h"

#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"

#include "col/ixscan.h"
#include "core/compat.h"

int
sift_ix_att_pos(Relation ix, AttrNumber att)
{
	if (att <= 0)
		return 0;
	for (int i = 0; i < ix->rd_index->indnatts; i++)
		if (ix->rd_index->indkey.values[i] == att)
			return index_can_return(ix, i + 1) ? i + 1 : 0;
	return 0;
}

void
sift_ixscan_init(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, const AttrNumber *atts, int natts)
{
	Assert(natts <= SIFT_IXSCAN_ATTS);
	*s = (SiftIxScan) {.rel = rel,.ix = ix,.snap = snap,.nkeys = nkeys,.natts = natts,.vmbuf = InvalidBuffer};
	s->ios = natts != SIFT_IXSCAN_ROW && rel->rd_rel->relam == HEAP_TABLE_AM_OID && snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC;
	for (int i = 0; i < natts; i++)
	{
		s->att[i] = atts[i];
		s->pos[i] = sift_ix_att_pos(ix, atts[i]);
		s->ios &= s->pos[i] > 0;
	}
}

void
sift_ixscan_init2(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b)
{
	const AttrNumber atts[] = {a, b};

	sift_ixscan_init(s, rel, ix, snap, nkeys, atts, 2);
}

void
sift_ixscan_rescan(SiftIxScan *s, ScanKey keys)
{
	if (s->scan == NULL)
	{
		s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys);
		s->scan->xs_want_itup = s->ios;
		s->slot = table_slot_create(s->rel, NULL);
		if (s->ios)
			s->islot = MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual);
	}
	index_rescan(s->scan, keys, s->nkeys, NULL, 0);
}

static bool
fetch_heap(SiftIxScan *s)
{
	do
	{
		if (index_fetch_heap(s->scan, s->slot))
			return true;
	} while (s->scan->xs_heap_continue);
	return false;
}

static TupleTableSlot *
index_row(SiftIxScan *s)
{
	TupleTableSlot *slot = s->islot;

	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	for (int i = 0; i < s->natts; i++)
		slot->tts_values[s->att[i] - 1] = index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]);
	return ExecStoreVirtualTuple(slot);
}

TupleTableSlot *
sift_ixscan_next_slot(SiftIxScan *s)
{
	if (!s->ios)
		return index_getnext_slot(s->scan, ForwardScanDirection, s->slot) ? s->slot : NULL;
	for (ItemPointer tid; (tid = index_getnext_tid(s->scan, ForwardScanDirection)) != NULL;)
	{
		const BlockNumber blk = ItemPointerGetBlockNumber(tid);

		CHECK_FOR_INTERRUPTS();
		if (VM_ALL_VISIBLE(s->rel, blk, &s->vmbuf))
		{
			PredicateLockPage(s->rel, blk, s->snap);
			return index_row(s);
		}
		if (fetch_heap(s))
			return s->slot;
	}
	return NULL;
}

bool
sift_ixscan_next(SiftIxScan *s, Datum *a, bool *na, Datum *b, bool *nb)
{
	TupleTableSlot *slot = sift_ixscan_next_slot(s);

	if (slot == NULL)
		return false;
	*a = slot_getattr(slot, s->att[0], na);
	*b = slot_getattr(slot, s->att[1], nb);
	return true;
}

void
sift_ixscan_end(SiftIxScan *s)
{
	if (BufferIsValid(s->vmbuf))
		ReleaseBuffer(s->vmbuf);
	if (s->islot != NULL)
		ExecDropSingleTupleTableSlot(s->islot);
	if (s->slot != NULL)
		ExecDropSingleTupleTableSlot(s->slot);
	if (s->scan != NULL)
		index_endscan(s->scan);
}
