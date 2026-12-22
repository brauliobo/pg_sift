/*
 * bm25/attr.c - captures INCLUDE values from the index build scan and reads them from the table for promotion or compaction.
 * A row never changes under its tid (an update that changes an indexed column gives the row a new one),
 * so the value a doc had when its segment was written is the one it keeps; a row that is gone (pruned, not yet removed from the index) leaves the doc
 * "unknown", which passes every test and is checked on the table as before. The columns past the first ones are checked on the table.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "storage/bufmgr.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "bm25/build/int.h"
#include "bm25/planner/planner.h"
#include "bm25/segment/segment.h"
#include "core/cmp.h"
#include "core/f1/store/store.h"

typedef struct HeapAttrs
{
	Relation	heap;
	TupleDesc	desc;
	TupleTableSlot *slot;		/* a table that is not a heap: the rows are fetched into it */
	int			ncols;
	AttrNumber	attno[SIFT_ATTR_MAXCOLS];
	Oid			type[SIFT_ATTR_MAXCOLS];
	SiftAttrSrc src;
} HeapAttrs;

static bool
intlike(Oid t)
{
	return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

int64
sift_attr_datum(Oid t, Datum d)
{
	switch (t)
	{
		case BOOLOID:
			return DatumGetBool(d) ? 1 : 0;
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		default:
			return DatumGetInt64(d);
	}
}

Datum
sift_attr_to_datum(Oid t, int64 v)
{
	switch (t)
	{
		case BOOLOID:
			return BoolGetDatum(v != 0);
		case INT2OID:
			return Int16GetDatum(v);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum(v);
		default:
			return Int64GetDatum(v);
	}
}

/*
 * Unpack an integer-like ArrayType datum into a sorted, deduplicated int64 set.
 * Returns -1 when the array exceeds max_n elements, 0 when empty or all-NULL,
 * or the unique non-NULL count with *out_set palloc'd.
 */
int
sift_attr_array_set(Datum d, int max_n, int64 **out_set, bool *any_null)
{
	ArrayType  *arr = DatumGetArrayTypeP(d);
	Oid			elemtype = ARR_ELEMTYPE(arr);
	int16		len;
	bool		byval;
	char		align;
	Datum	   *elems;
	bool	   *nulls;
	int			n,
				m = 0,
				u = 0;
	int64	   *set;

	*out_set = NULL;
	*any_null = false;
	get_typlenbyvalalign(elemtype, &len, &byval, &align);
	deconstruct_array(arr, elemtype, len, byval, align, &elems, &nulls, &n);
	if (n == 0 || n > max_n)
	{
		pfree(elems);
		pfree(nulls);
		return n == 0 ? 0 : -1;
	}
	set = palloc((Size) n * sizeof(int64));
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
			*any_null = true;
		else
			set[m++] = sift_attr_datum(elemtype, elems[i]);
	}
	pfree(elems);
	pfree(nulls);
	if (m == 0)
	{
		pfree(set);
		return 0;
	}
	qsort(set, m, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < m; i++)
		if (u == 0 || set[u - 1] != set[i])
			set[u++] = set[i];
	*out_set = set;
	return u;
}

uint16
sift_build_attr_layout(Relation index, Oid *types)
{
	int			nkey = IndexRelationGetNumberOfKeyAttributes(index),
				ncols = Min(IndexRelationGetNumberOfAttributes(index) - nkey, SIFT_ATTR_MAXCOLS);
	uint16		layout = ncols;

	for (int c = 0; c < ncols; c++)
	{
		types[c] = TupleDescAttr(RelationGetDescr(index), nkey + c)->atttypid;
		if (intlike(types[c]))
			layout |= 1 << (8 + c);
	}
	return layout;
}

void
sift_build_attr_capture(const BuildState *bs, PageDoc *doc, const Datum *values, const bool *isnull)
{
	int			nkey = IndexRelationGetNumberOfKeyAttributes(bs->index);
	uint8		stored = SIFT_ATTR_INTLIKE(bs->attr_layout);

	for (int c = 0; c < SIFT_ATTR_COLS(bs->attr_layout); c++)
	{
		if (isnull[nkey + c])
			doc->nulls |= 1 << c;
		else if (stored & (1 << c))
			doc->attrs[c] = sift_attr_datum(bs->attr_types[c], values[nkey + c]);
	}
}

static void
heap_fetch_attrs(void *arg, BlockNumber blk, const OffsetNumber *offs, int n, int64 *vals, uint8 *state)
{
	HeapAttrs  *h = arg;
	Buffer		buf = InvalidBuffer;
	Page		page = NULL;
	OffsetNumber maxoff = 0;

	for (int i = 0; i < n * h->ncols; i++)
		state[i] = SIFT_AV_UNKNOWN;
	if (blk < RelationGetNumberOfBlocks(h->heap))
	{
		buf = ReadBuffer(h->heap, blk);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		maxoff = PageGetMaxOffsetNumber(page);
	}
	for (int i = 0; i < n && buf != InvalidBuffer; i++)
	{
		OffsetNumber off = offs[i];
		ItemId		lp;
		HeapTupleData tup;

		if (off > maxoff)
			continue;
		lp = PageGetItemId(page, off);
		/* the index entry of a HOT chain is its root, which pruning turned into a redirect; the versions of a chain hold the same INCLUDE values (a change of one is not HOT) */
		if (ItemIdIsRedirected(lp))
		{
			off = ItemIdGetRedirect(lp);
			if (off > maxoff)
				continue;
			lp = PageGetItemId(page, off);
		}
		if (!ItemIdIsNormal(lp))
			continue;
		tup.t_data = (HeapTupleHeader) PageGetItem(page, lp);
		tup.t_len = ItemIdGetLength(lp);
		tup.t_tableOid = RelationGetRelid(h->heap);
		ItemPointerSet(&tup.t_self, blk, off);
		for (int c = 0; c < h->ncols; c++)
		{
			bool		isnull;
			Datum		d;

			if (!h->src.intlike[c])
				continue;
			d = heap_getattr(&tup, h->attno[c], h->desc, &isnull);
			vals[c * n + i] = isnull ? 0 : sift_attr_datum(h->type[c], d);
			state[c * n + i] = isnull ? SIFT_AV_NULL : SIFT_AV_VALUE;
		}
	}
	if (buf != InvalidBuffer)
		UnlockReleaseBuffer(buf);
}

static void
table_fetch_attrs(void *arg, BlockNumber blk, const OffsetNumber *offs, int n, int64 *vals, uint8 *state)
{
	HeapAttrs  *h = arg;

	for (int i = 0; i < n * h->ncols; i++)
		state[i] = SIFT_AV_UNKNOWN;
	for (int i = 0; i < n; i++)
	{
		ItemPointerData tid;

		ItemPointerSet(&tid, blk, offs[i]);
		if (!table_tuple_fetch_row_version(h->heap, &tid, SnapshotAny, h->slot))
			continue;
		for (int c = 0; c < h->ncols; c++)
		{
			bool		isnull;
			Datum		d;

			if (!h->src.intlike[c])
				continue;
			d = slot_getattr(h->slot, h->attno[c], &isnull);
			vals[c * n + i] = isnull ? 0 : sift_attr_datum(h->type[c], d);
			state[c * n + i] = isnull ? SIFT_AV_NULL : SIFT_AV_VALUE;
		}
	}
}

static void
heap_attrs_close(void *arg)
{
	HeapAttrs  *h = arg;

	if (h->slot)
		ExecDropSingleTupleTableSlot(h->slot);
	table_close(h->heap, AccessShareLock);
}

SiftAttrSrc *
sift_attr_src(SiftWriteTarget *wt, MemoryContext mcxt)
{
	Relation	index = sift_wt_index(wt);
	Form_pg_index ix = index->rd_index;
	HeapAttrs  *h;
	int			nkey = IndexRelationGetNumberOfKeyAttributes(index);

	if (IndexRelationGetNumberOfAttributes(index) <= nkey)
		return NULL;
	TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_ATTR_SOURCE);
	h = MemoryContextAllocZero(mcxt, sizeof(HeapAttrs));
	h->heap = table_open(ix->indrelid, AccessShareLock);
	h->desc = RelationGetDescr(h->heap);
	if (h->heap->rd_rel->relam != HEAP_TABLE_AM_OID)
	{
		MemoryContext old = MemoryContextSwitchTo(mcxt);

		h->slot = table_slot_create(h->heap, NULL);
		MemoryContextSwitchTo(old);
	}
	h->ncols = Min(IndexRelationGetNumberOfAttributes(index) - nkey, SIFT_ATTR_MAXCOLS);
	for (int c = 0; c < h->ncols; c++)
	{
		h->attno[c] = ix->indkey.values[nkey + c];
		h->type[c] = TupleDescAttr(h->desc, h->attno[c] - 1)->atttypid;
		h->src.intlike[c] = intlike(h->type[c]);
	}
	h->src.ncols = h->ncols;
	h->src.fetch = h->slot ? table_fetch_attrs : heap_fetch_attrs;
	h->src.arg = h;
	h->src.close = heap_attrs_close;
	return &h->src;
}
