/*
 * col/v1_engine/gorder_cursor.c - the global order of a leaf of a Format 1 index as the rows a snapshot sees (gorder_cursor.h): the merge of the order of the sources (col/v1/amscan/ord_merge.h),
 * each entry confirmed by what its unit knows of the row or by the heap.
 */
#include "postgres.h"

#include "access/tableam.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "utils/rel.h"

#include "col/col.h"
#include "col/v1/gorder/gorder.h"
#include "col/v1/reader.h"
#include "col/v1_engine/gorder_cursor.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sift.h"

struct SiftV1GOrdKeep
{
	MemoryContext cx;			/* the reader's, reset when another is opened */
	void	   *reader;
	Oid			index;
	Snapshot	snapshot;
};

struct SiftV1GOrd
{
	SiftV1GOrdSpec spec;
	void	   *reader;
	bool		own;			/* the reader is the cursor's own, closed with it */
	SiftOrdMerge *m;
	bool		over;
	uint64		examined;
	uint64		fetched;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;		/* the row of the entry sift_v1_gord_next gave */
	TupleTableSlot *xslot;		/* the row of an exact entry asked for after (sift_v1_gord_row) */
	BlockNumber nblocks;
};

static int64
key_of(Oid typid, Datum d)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		default:
			return DatumGetInt64(d);
	}
}

static bool
fetch_row(SiftV1GOrd *g, const ItemPointerData *entry, TupleTableSlot *slot)
{
	ItemPointerData tid = *entry;
	bool		call_again = false,
				all_dead,
				found;

	found = ItemPointerGetBlockNumber(&tid) < g->nblocks && table_index_fetch_tuple(g->fetch, &tid, g->spec.snapshot, slot, &call_again, &all_dead);
	g->fetched += found;
	return found;
}

/* the key of the heap row is the entry's: a text key compares the string of the entry, an integer one the key (check: the block has it exactly) */
static bool
heap_key_is(SiftV1GOrd *g, bool isnull, int64 key, bool check, const char *str, uint32 slen)
{
	bool		hnull;
	Datum		d = slot_getattr(g->slot, g->spec.heap_att, &hnull);

	if (hnull != isnull || hnull)
		return hnull == isnull;
	if (OidIsValid(g->spec.collid))
	{
		struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

		return VARSIZE_ANY_EXHDR(v) == slen && memcmp(VARDATA_ANY(v), str, slen) == 0;
	}
	return !check || key_of(g->spec.typid, d) == key;
}

bool
sift_v1_gord_next(SiftV1GOrd *g, SiftV1GRow *row)
{
	if (!sift_ordm_next(g->m, &row->key, &row->isnull, &row->tid))
		return false;
	if (++g->examined > g->spec.budget || g->fetched > g->spec.fetches)
	{
		g->over = true;
		return false;
	}
	row->src = sift_ordm_src(g->m);
	row->str = OidIsValid(g->spec.collid) && !row->isnull ? sift_ordm_str(g->m, &row->slen) : NULL;
	row->exact = sift_ordm_state(g->m, &row->tid) == SIFT_GORD_EXACT;
	row->held = false;
	return true;
}

bool
sift_v1_gord_confirm(SiftV1GOrd *g, SiftV1GRow *row)
{
	row->held = fetch_row(g, &row->tid, g->slot) && heap_key_is(g, row->isnull, row->key, true, row->str, row->slen);
	return row->held;
}

/* the rows of the entries the cut left to the heap: those it finds with the key of their entry */
static uint64
pending_rows(SiftV1GOrd *g)
{
	uint32		n;
	uint64		rows = 0;
	const SiftOrdPend *pend = sift_ordm_pending(g->m, &n);

	for (uint32 i = 0; i < n; i++)
	{
		ItemPointerData tid;
		const char *str = NULL;
		uint32		slen = 0;

		sift_key_to_tid(pend[i].tid, &tid);
		if (!fetch_row(g, &tid, g->slot))
			continue;
		if (OidIsValid(g->spec.collid))
			str = sift_ordm_pend_str(g->m, &pend[i], &slen);
		rows += heap_key_is(g, false, pend[i].key, pend[i].check, str, slen);
	}
	sift_ordm_pending_done(g->m);
	return rows;
}

uint64
sift_v1_gord_skip(SiftV1GOrd *g, uint64 n)
{
	const uint64 exact = sift_ordm_skip(g->m, (uint32) Min(n, (uint64) PG_UINT32_MAX));

	return exact + pending_rows(g);
}

TupleTableSlot *
sift_v1_gord_row(SiftV1GOrd *g, SiftV1GRow *row)
{
	bool		found;

	if (row->held)
		return g->slot;
	found = fetch_row(g, &row->tid, g->xslot);
	SIFT_INVARIANT(found, "the heap holds no row at the address (%u,%u) of an exact entry of index %u", ItemPointerGetBlockNumber(&row->tid),
				   ItemPointerGetOffsetNumber(&row->tid), RelationGetRelid(g->spec.index));
	return g->xslot;
}

void
sift_v1_gord_values(SiftV1GOrd *g, int leaf, const int *src, const SiftKey *tid, uint32 n, int64 *val, uint8 *st)
{
	sift_ordm_values(g->m, leaf, src, tid, n, val, st);
}

uint64
sift_v1_gord_fetched(const SiftV1GOrd *g)
{
	return g->fetched;
}

bool
sift_v1_gord_short(const SiftV1GOrd *g)
{
	return sift_ordm_short(g->m);
}

uint64
sift_v1_gord_examined(const SiftV1GOrd *g)
{
	return g->examined;
}

bool
sift_v1_gord_over(const SiftV1GOrd *g)
{
	return g->over;
}

SiftV1GOrdKeep *
sift_v1_gord_keep_new(MemoryContext cx)
{
	SiftV1GOrdKeep *k = MemoryContextAllocZero(cx, sizeof(SiftV1GOrdKeep));

	k->cx = sift_mem_allocset_create(cx, "sift v1 gorder kept reader");
	return k;
}

void
sift_v1_gord_keep_end(SiftV1GOrdKeep *k)
{
	if (k->reader != NULL)
		sift_v1_idx_reader.close(k->reader);
	MemoryContextDelete(k->cx);
}

/* the reader the walks before left when it can read this one, else a new one */
static void *
keep_reader(SiftV1GOrdKeep *k, const SiftV1GOrdSpec *spec)
{
	if (k->reader != NULL && k->index == RelationGetRelid(spec->index) && k->snapshot == spec->snapshot && sift_col_rescan(sift_v1_idx_colsource(k->reader)))
		return k->reader;
	if (k->reader != NULL)
		sift_v1_idx_reader.close(k->reader);
	MemoryContextReset(k->cx);
	k->index = RelationGetRelid(spec->index);
	k->snapshot = spec->snapshot;
	return k->reader = sift_v1_idx_reader.open(spec->heap, spec->index, spec->snapshot, k->cx, NULL);
}

SiftV1GOrd *
sift_v1_gord_open(MemoryContext cx, const SiftV1GOrdSpec *spec, SiftV1GOrdKeep *keep)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftV1GOrd *g = palloc0(sizeof(SiftV1GOrd));

	g->spec = *spec;
	g->own = keep == NULL;
	g->reader = g->own ? sift_v1_idx_reader.open(spec->heap, spec->index, spec->snapshot, cx, NULL) : keep_reader(keep, spec);
	g->m = sift_ordm_open(sift_v1_idx_colsource(g->reader), spec->leaf, (int) spec->rows, spec->desc, spec->nulls_first, spec->collid, spec->bound, cx);
	if (g->m == NULL)
	{
		if (g->own)
			sift_v1_idx_reader.close(g->reader);
		MemoryContextSwitchTo(old);
		return NULL;
	}
	g->fetch = sift_table_index_fetch_begin(spec->heap);
	g->slot = table_slot_create(spec->heap, NULL);
	g->xslot = table_slot_create(spec->heap, NULL);
	g->nblocks = RelationGetNumberOfBlocks(spec->heap);
	MemoryContextSwitchTo(old);
	return g;
}

void
sift_v1_gord_close(SiftV1GOrd *g)
{
	table_index_fetch_end(g->fetch);
	ExecDropSingleTupleTableSlot(g->slot);
	ExecDropSingleTupleTableSlot(g->xslot);
	if (g->own)
		sift_v1_idx_reader.close(g->reader);
}

void
sift_v1_gord_fetches(SiftV1GOrd *g, uint64 fetches)
{
	g->spec.fetches = fetches;
}

uint64
sift_v1_gord_zone_rows(const SiftV1GOrd *g, const SiftColZoneTest *tests, int ntests)
{
	return sift_col_zone_rows(sift_v1_idx_colsource(g->reader), tests, ntests, g->spec.leaf, g->spec.desc, g->spec.rows);
}

int
sift_v1_gord_grouped(const SiftV1GOrd *g)
{
	return sift_ordm_group(g->m);
}
