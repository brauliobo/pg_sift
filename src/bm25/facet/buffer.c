#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "port/pg_bswap.h"

#include "bm25/facet/buffer.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/wbuf.h"
#include "core/compat.h"

/* Buffer lanes can interleave heap ranges. A big-endian key orders the records for all later chunks. */
static void
read_buffer(SiftFacetBuffer *b, Relation index, const SiftSegEntry *entry, uint32 cutoff, TupleTableSlot *put, SiftFacetVisit visit, void *arg)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, read_buffer_visits, count));
	SiftWbufReader *r = sift_wbuf_open(index, entry, CurrentMemoryContext, NULL, NULL);
	SiftWbufDoc	doc;

	SIFT_FACET_ADD(opens, 1);
	while (sift_wbuf_next(r, &doc))
	{
		SiftKey		key = sift_key_from_tid(&doc.tid);

		CHECK_FOR_INTERRUPTS();
		SIFT_FACET_ADD(docs, 1);
		if (doc.deleted || doc.nterms == 0)
			continue;
		Assert(doc.nterms == 1);
		if (sift_block_sb(sift_key_block(key)) >= cutoff)
		{
			union
			{
				bytea		v;
				char		raw[VARHDRSZ + sizeof(key) + SIFT_MAX_TERM_BYTES];
			}			rec;

			SIFT_FACET_ADD(ordered, 1);
			key = pg_hton64(key);
			SET_VARSIZE(&rec.v, VARHDRSZ + sizeof(key) + doc.len[0]);
			memcpy(VARDATA(&rec.v), &key, sizeof(key));
			memcpy(VARDATA(&rec.v) + sizeof(key), doc.terms, doc.len[0]);
			ExecClearTuple(put);
			put->tts_values[0] = PointerGetDatum(&rec.v);
			put->tts_isnull[0] = false;
			ExecStoreVirtualTuple(put);
			tuplesort_puttupleslot(b->ordered, put);
		}
		else
			visit(arg, key, doc.terms, doc.len[0]);
	}
	sift_wbuf_close(r);
}

void
sift_facet_buffer_count(SiftFacetBuffer *b, SiftIndexState *st, uint32 cutoff, int kb, SiftFacetVisit visit, void *arg)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, facet_buffer_count_visits, count));
	if (!b->ordered)
	{
		TupleTableSlot *put = NULL;

		if (cutoff != UINT32_MAX)
		{
			AttrNumber	col = 1;
			Oid			op = ByteaLessOperator,
						coll = InvalidOid;
			bool		nulls_first = false;

			/*
			 * Heap sort instead of tuplesort_begin_datum: PostgreSQL < 18.7
			 * tuplesort_putdatum() passes tuplen=0 for by-reference datums and
			 * fails to account for payload memory or spill within workMem.
			 */
			b->desc = CreateTemplateTupleDesc(1);
			TupleDescInitEntry(b->desc, 1, "r", BYTEAOID, -1, 0);
			sift_tupdesc_finalize(b->desc);
			b->ordered = tuplesort_begin_heap(b->desc, 1, &col, &op, &coll, &nulls_first,
											  Min(256, kb), NULL, TUPLESORT_NONE);
			put = MakeSingleTupleTableSlot(b->desc, &TTSOpsVirtual);
		}
		for (int i = 0; i < st->dir->nsegs; i++)
			if (st->dir->segs[i].kind != SIFT_SEG_IMMUTABLE)
				read_buffer(b, st->index, &st->dir->segs[i], cutoff, put, visit, arg);
		if (put)
			ExecDropSingleTupleTableSlot(put);
		if (b->ordered)
		{
			b->slot = MakeSingleTupleTableSlot(b->desc, &TTSOpsMinimalTuple);
			tuplesort_performsort(b->ordered);
#ifdef SIFT_TESTING
			TuplesortInstrumentation stats;

			tuplesort_get_stats(b->ordered, &stats);
			if (stats.spaceType == SORT_SPACE_TYPE_DISK)
				SIFT_FACET_ADD(order_disk_kb, stats.spaceUsed);
			else
				SIFT_FACET_ADD(order_mem_kb, stats.spaceUsed);
#endif
		}
		return;
	}
	for (;;)
	{
		Datum		value;
		bool		isnull;
		bytea	   *rec;
		const char *data;
		int			size;
		SiftKey		key;

		CHECK_FOR_INTERRUPTS();
		if (!b->has_next)
		{
			if (!tuplesort_gettupleslot(b->ordered, true, false, b->slot, NULL))
				break;
			SIFT_FACET_ADD(consumed, 1);
			b->has_next = true;
		}
		value = slot_getattr(b->slot, 1, &isnull);
		rec = DatumGetByteaPP(value);
		data = VARDATA_ANY(rec);
		size = VARSIZE_ANY_EXHDR(rec);
		memcpy(&key, data, sizeof(key));
		key = pg_ntoh64(key);
		if (sift_block_sb(sift_key_block(key)) >= cutoff)
		{
			if ((Pointer) rec != DatumGetPointer(value))
				pfree(rec);
			break;
		}
		visit(arg, key, data + sizeof(key), size - (int) sizeof(key));
		if ((Pointer) rec != DatumGetPointer(value))
			pfree(rec);
		ExecClearTuple(b->slot);
		b->has_next = false;
	}
}

void
sift_facet_buffer_close(SiftFacetBuffer *b)
{
	if (b->slot)
		ExecDropSingleTupleTableSlot(b->slot);
	if (b->ordered)
		tuplesort_end(b->ordered);
	if (b->desc)
		FreeTupleDesc(b->desc);
}
