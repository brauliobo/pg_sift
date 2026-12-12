#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "port/pg_bswap.h"

#include "bm25/facet/buffer.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/wbuf.h"

/* Buffer lanes can interleave heap ranges. A big-endian key orders the records for all later chunks. */
static void
read_buffer(SiftFacetBuffer *b, Relation index, const SiftSegEntry *entry, uint32 cutoff, SiftFacetVisit visit, void *arg)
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
			tuplesort_putdatum(b->ordered, PointerGetDatum(&rec.v), false);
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
		if (cutoff != UINT32_MAX)
			b->ordered = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false,
											   Min(256, kb), NULL, TUPLESORT_NONE);
		for (int i = 0; i < st->dir->nsegs; i++)
			if (st->dir->segs[i].kind != SIFT_SEG_IMMUTABLE)
				read_buffer(b, st->index, &st->dir->segs[i], cutoff, visit, arg);
		if (b->ordered)
		{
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
		SiftKey		key;

		CHECK_FOR_INTERRUPTS();
		if (!b->next)
		{
			if (!tuplesort_getdatum(b->ordered, true, false, &value, &isnull, NULL))
				break;
			SIFT_FACET_ADD(consumed, 1);
			b->next = DatumGetByteaP(value);
		}
		memcpy(&key, VARDATA(b->next), sizeof(key));
		key = pg_ntoh64(key);
		if (sift_block_sb(sift_key_block(key)) >= cutoff)
			break;
		visit(arg, key, VARDATA(b->next) + sizeof(key), VARSIZE(b->next) - VARHDRSZ - sizeof(key));
		b->next = NULL;
	}
}

void
sift_facet_buffer_close(SiftFacetBuffer *b)
{
	if (b->ordered)
		tuplesort_end(b->ordered);
}
