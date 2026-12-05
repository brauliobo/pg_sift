/*
 * col/f2/scope/ixscan.c - the rows (a, b) of a btree of a scope relation, index only where PostgreSQL would read it so (ixscan.h).
 */
#include "postgres.h"

#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"

#include "col/f2/scope/ixscan.h"
#include "core/compat.h"

int
sift_f2s_ix_att_pos(Relation ix, AttrNumber att)
{
	if (att <= 0)
		return 0;
	for (int i = 0; i < ix->rd_index->indnatts; i++)
		if (ix->rd_index->indkey.values[i] == att)
			return index_can_return(ix, i + 1) ? i + 1 : 0;
	return 0;
}

void
sift_f2s_ixscan_init(SiftF2sIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b)
{
	*s = (SiftF2sIxScan) {.rel = rel,.ix = ix,.snap = snap,.nkeys = nkeys,.att = {a, b},
		.pos = {sift_f2s_ix_att_pos(ix, a), sift_f2s_ix_att_pos(ix, b)},.vmbuf = InvalidBuffer};
	s->ios = s->pos[0] > 0 && s->pos[1] > 0 && rel->rd_rel->relam == HEAP_TABLE_AM_OID && snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC;
}

void
sift_f2s_ixscan_rescan(SiftF2sIxScan *s, ScanKey keys)
{
	if (s->scan == NULL)
	{
		s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys);
		s->scan->xs_want_itup = s->ios;
		s->slot = table_slot_create(s->rel, NULL);
	}
	index_rescan(s->scan, keys, s->nkeys, NULL, 0);
}

static bool
fetch_heap(SiftF2sIxScan *s)
{
	do
	{
		if (index_fetch_heap(s->scan, s->slot))
			return true;
	} while (s->scan->xs_heap_continue);
	return false;
}

bool
sift_f2s_ixscan_next(SiftF2sIxScan *s, Datum *a, bool *na, Datum *b, bool *nb)
{
	if (!s->ios)
	{
		if (!index_getnext_slot(s->scan, ForwardScanDirection, s->slot))
			return false;
		*a = slot_getattr(s->slot, s->att[0], na);
		*b = slot_getattr(s->slot, s->att[1], nb);
		return true;
	}
	for (ItemPointer tid; (tid = index_getnext_tid(s->scan, ForwardScanDirection)) != NULL;)
	{
		const BlockNumber blk = ItemPointerGetBlockNumber(tid);

		CHECK_FOR_INTERRUPTS();
		if (VM_ALL_VISIBLE(s->rel, blk, &s->vmbuf))
		{
			PredicateLockPage(s->rel, blk, s->snap);
			*a = index_getattr(s->scan->xs_itup, s->pos[0], s->scan->xs_itupdesc, na);
			*b = index_getattr(s->scan->xs_itup, s->pos[1], s->scan->xs_itupdesc, nb);
			return true;
		}
		if (fetch_heap(s))
		{
			*a = slot_getattr(s->slot, s->att[0], na);
			*b = slot_getattr(s->slot, s->att[1], nb);
			return true;
		}
	}
	return false;
}

void
sift_f2s_ixscan_end(SiftF2sIxScan *s)
{
	if (BufferIsValid(s->vmbuf))
		ReleaseBuffer(s->vmbuf);
	if (s->slot != NULL)
		ExecDropSingleTupleTableSlot(s->slot);
	if (s->scan != NULL)
		index_endscan(s->scan);
}
