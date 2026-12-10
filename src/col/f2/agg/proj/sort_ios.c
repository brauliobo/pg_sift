/*
 * col/f2/agg/proj/sort_ios.c - the row of Sift Projection Scan from the cells of the projection (col/f2/agg/proj/sort_ios.h).
 */
#include "postgres.h"

#include "access/visibilitymap.h"
#include "catalog/pg_type_d.h"
#include "utils/snapmgr.h"

#include "col/f2/agg/proj/sort_ios.h"
#include "col/f2/derived/derived.h"

bool
sift_agg_sort_ios_type(Oid type)
{
	switch (type)
	{
		case BOOLOID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case TEXTOID:
		case VARCHAROID:
		case UUIDOID:
		case NUMERICOID:
		case FLOAT4OID:
		case FLOAT8OID:
		case BYTEAOID:
			return true;
		default:
			return false;
	}
}

bool
sift_agg_sort_ios_fill(TupleTableSlot *slot, const SortIosCols *cols, const SiftF2Store *store, const SiftCell *row, MemoryContext cx)
{
	const TupleDesc td = slot->tts_tupleDescriptor;

	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, td->natts * sizeof(bool));
	for (int i = 0; i < cols->n; i++)
	{
		const SiftCell *cell = &row[cols->leaf[i]];
		const int	at = cols->att[i] - 1;

		if (cell->tag != 0)
			return false;
		slot->tts_isnull[at] = cell->isnull;
		slot->tts_values[at] = cell->isnull ? (Datum) 0 : sift_derived_scalar_datum(store, TupleDescAttr(td, at), cols->leaf[i], *cell, cx);
	}
	ExecStoreVirtualTuple(slot);
	return true;
}

bool
sift_agg_sort_ios_answers(SiftVisF2Guard *guard, Snapshot snap, Relation rel, uint64 addr, Buffer *vmbuf)
{
	if (guard == NULL || guard->remapped || guard->moved || !IsMVCCSnapshot(snap))
		return false;
	if ((visibilitymap_get_status(rel, (BlockNumber) (addr >> 16), vmbuf) & VISIBILITYMAP_ALL_VISIBLE) == 0)
		return false;
	return sift_vis_f2_current(guard);
}
