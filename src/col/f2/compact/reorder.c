#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "lib/stringinfo.h"
#include "utils/tuplesort.h"

#include "col/f2/compact/reorder.h"

struct SiftCompactReorder
{
	Tuplesortstate *sort;
	const SiftPartSpec *spec;
	StringInfoData data;
	SiftCell   *cells;
	SiftCell  **elem;
	MemoryContext rowcx;
};

typedef struct ReorderVersion
{
	uint64		tid;
	uint32		xmin;
	uint32		cmin;
} ReorderVersion;

SiftCompactReorder *
sift_compact_reorder_begin(const SiftPartSpec *spec, Size budget)
{
	SiftCompactReorder *s = palloc0(sizeof(*s));

	s->sort = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, Max(64, budget / 1024), NULL, TUPLESORT_NONE);
	s->spec = spec;
	initStringInfo(&s->data);
	s->cells = palloc(spec->ncols * sizeof(SiftCell));
	s->elem = palloc0(spec->ncols * sizeof(SiftCell *));
	s->rowcx = AllocSetContextCreate(CurrentMemoryContext, "sift reorder row", ALLOCSET_SMALL_SIZES);
	return s;
}

static void
put_bytes(StringInfo buf, const char *ptr, uint32 len)
{
	appendBinaryStringInfo(buf, (const char *) &len, sizeof(len));
	if (len > 0)
		appendBinaryStringInfo(buf, ptr, len);
}

static void
put_cell(StringInfo buf, SiftCellKind kind, SiftCell cell)
{
	appendStringInfoChar(buf, cell.isnull);
	appendStringInfoChar(buf, cell.tag);
	if (cell.isnull)
		put_bytes(buf, cell.xp, cell.xplen);
	else if (kind == SIFT_CELL_INT)
		appendBinaryStringInfo(buf, (const char *) &cell.i, sizeof(cell.i));
	else if (kind == SIFT_CELL_F8)
		appendBinaryStringInfo(buf, (const char *) &cell.f, sizeof(cell.f));
	else
		put_bytes(buf, cell.s, cell.slen);
}

void
sift_compact_reorder_add(SiftCompactReorder *s, const SiftRowBuf *rb)
{
	for (int r = 0; r < rb->n; r++)
	{
		ReorderVersion ver = {rb->tid[r], rb->xmin[r], rb->cmin[r]};

		resetStringInfo(&s->data);
		appendBinaryStringInfo(&s->data, "\0\0\0\0", VARHDRSZ);
		appendBinaryStringInfo(&s->data, (const char *) rb->keys[r], SIFT_BOUND_BYTES);
		appendBinaryStringInfo(&s->data, (const char *) &ver, sizeof(ver));
		for (int c = 0; c < rb->ncols; c++)
			if (!sift_rowbuf_is_child(rb, c))
				put_cell(&s->data, rb->kinds[c], sift_rowbuf_cell(rb, c, r));
		for (int c = 0; c < rb->ncols; c++)
			if (sift_rowbuf_is_child(rb, c))
			{
				const uint32 *start = rb->estart[rb->parent[c]];

				for (uint32 j = start[r]; j < start[r + 1]; j++)
					put_cell(&s->data, rb->kinds[c], sift_rowbuf_cell(rb, c, j));
			}
		SET_VARSIZE(s->data.data, s->data.len);
		tuplesort_putdatum(s->sort, PointerGetDatum(s->data.data), false);
	}
}

static void
get_fixed(const char **ptr, void *out, Size len)
{
	memcpy(out, *ptr, len);
	*ptr += len;
}

static const char *
get_bytes(const char **ptr, uint32 *len)
{
	const char *out;

	get_fixed(ptr, len, sizeof(*len));
	out = *ptr;
	*ptr += *len;
	return *len > 0 ? out : NULL;
}

static SiftCell
get_cell(const char **ptr, SiftCellKind kind)
{
	SiftCell cell = {0};

	get_fixed(ptr, &cell.isnull, 1);
	get_fixed(ptr, &cell.tag, 1);
	if (cell.isnull)
		cell.xp = get_bytes(ptr, &cell.xplen);
	else if (kind == SIFT_CELL_INT)
		get_fixed(ptr, &cell.i, sizeof(cell.i));
	else if (kind == SIFT_CELL_F8)
		get_fixed(ptr, &cell.f, sizeof(cell.f));
	else
	{
		cell.s = get_bytes(ptr, &cell.slen);
		if (cell.slen == 0)
			cell.s = "";
	}
	return cell;
}

void
sift_compact_reorder_sort(SiftCompactReorder *s)
{
	pfree(s->data.data);
	tuplesort_performsort(s->sort);
}

bool
sift_compact_reorder_next(SiftCompactReorder *s, SiftEpochSink *es, const SiftCompactCut *cut, SiftEpochNewRbFn new_rb, void *rb_ctx)
{
	Datum		datum;
	bool		isnull;
	const char *ptr;
	const uint8 *key;
	ReorderVersion ver;
	const SiftPartSpec *spec = s->spec;
	int			time_col = spec->time_cols[cut->slot] - 1;
	bool		split = sift_epoch_cut_splits(cut, spec);
	int64		ep = 0;
	int			b;
	SiftRowBuf *dst;

	if (!tuplesort_getdatum(s->sort, true, false, &datum, &isnull, NULL))
		return false;
	ptr = VARDATA_ANY(DatumGetPointer(datum));
	key = (const uint8 *) ptr;
	ptr += SIFT_BOUND_BYTES;
	get_fixed(&ptr, &ver, sizeof(ver));
	for (int c = 0; c < spec->ncols; c++)
		if (spec->parent == NULL || spec->parent[c] < 0)
			s->cells[c] = get_cell(&ptr, spec->kinds[c]);
	for (int c = 0; spec->parent != NULL && c < spec->ncols; c++)
		if (spec->parent[c] >= 0)
		{
			const SiftCell *parent = &s->cells[spec->parent[c]];
			uint32		n = parent->isnull ? 0 : parent->i;

			s->elem[c] = n == 0 ? NULL : MemoryContextAlloc(s->rowcx, n * sizeof(SiftCell));
			for (uint32 j = 0; j < n; j++)
				s->elem[c][j] = get_cell(&ptr, spec->kinds[c]);
		}
	if (split)
	{
		if (cut->epoch_kind == SIFT_EPOCH_NONE)
			ep = (!s->cells[time_col].isnull && s->cells[time_col].i < cut->at) ? 1 : 0;
		else
			ep = s->cells[time_col].isnull ? SIFT_EPOCH_NULL : sift_epoch_of(cut, s->cells[time_col].i);
	}
	b = sift_epoch_sink_ensure(es, ep);
	if (es->items[b].rb == NULL)
		es->items[b].rb = new_rb(rb_ctx, spec);
	dst = es->items[b].rb;
	sift_rowbuf_add(dst, ver.tid, ver.xmin, ver.cmin, 0, key, s->cells, (const SiftCell *const *) s->elem);
	MemoryContextReset(s->rowcx);
	return true;
}

void
sift_compact_reorder_end(SiftCompactReorder *s)
{
	tuplesort_end(s->sort);
	MemoryContextDelete(s->rowcx);
	pfree(s->cells);
	pfree(s->elem);
	pfree(s);
}
