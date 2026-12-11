#include "bm25/build/int.h"
#include "bm25/runs_int.h"
#include "bm25/runs/int.h"
#include "core/cmp.h"
#include "core/limits.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "utils/tuplesort.h"

#define DOCUMENT_SORT_KB 64

Size
sift_build_document_space(void)
{
	/* One sort, a TOAST history and window, and the input, positions and run file buffers. */
	return DOCUMENT_SORT_KB * 1024 + 65536 + 7 * BLCKSZ;
}

typedef struct Occurrence
{
	char term[SIFT_MAX_TERM_BYTES];
	int len;
	uint32 pos;
	uint32 count;
	uint32 step;
	bool positioned;
} Occurrence;

typedef struct DocumentSort
{
	Tuplesortstate *sort;
	Occurrence event;
	Occurrence pending[BLCKSZ / sizeof(Occurrence)];
} DocumentSort;

static void
put_event(DocumentSort *ds, const Occurrence *e)
{
	char data[VARHDRSZ + 2 * SIFT_MAX_TERM_BYTES + 1 + 3 * sizeof(uint32) + 1] pg_attribute_aligned(MAXIMUM_ALIGNOF);
	bytea *tuple = (bytea *) data;
	uint8 *p = (uint8 *) VARDATA(tuple);
	uint32 pos = pg_hton32(e->pos);
	uint32 count = pg_hton32(e->count);
	uint32 step = pg_hton32(e->step);

	for (int i = 0; i < e->len; i++)
	{
		uint8 c = e->term[i];

		if (c < 2)
			*p++ = 1, c++;
		*p++ = c;
	}
	*p++ = 0;
	memcpy(p, &pos, sizeof(pos));
	p += sizeof(pos);
	memcpy(p, &count, sizeof(count));
	p += sizeof(count);
	memcpy(p, &step, sizeof(step));
	p += sizeof(step);
	*p++ = e->positioned;
	SET_VARSIZE(tuple, p - (uint8 *) tuple);
	tuplesort_putdatum(ds->sort, PointerGetDatum(tuple), false);
}

static void
put_occurrence(void *arg, const char *term, int len, uint32 pos, bool positioned)
{
	DocumentSort *ds = arg;
	Occurrence *e = &ds->pending[sift_term_hash(term, len) % lengthof(ds->pending)];

	if (e->len == len && memcmp(e->term, term, len) == 0)
	{
		uint32 step = pos - (e->pos + (e->count - 1) * e->step);

		if (!positioned || e->count == 1 || step == e->step)
		{
			e->step = step;
			e->count++;
			return;
		}
	}
	if (e->len)
		put_event(ds, e);
	*e = (Occurrence) {.len = len, .pos = pos, .count = 1, .positioned = positioned};
	memcpy(e->term, term, len);
}

static bool
get_event(DocumentSort *ds)
{
	Datum val;
	bool isnull;
	Occurrence *e = &ds->event;

	if (!tuplesort_getdatum(ds->sort, true, false, &val, &isnull, NULL))
	{
		e->len = 0;
		return false;
	}
	const uint8 *p = (const uint8 *) VARDATA_ANY(DatumGetPointer(val));
	uint32 pos, count, step;

	e->len = 0;
	while (*p)
	{
		uint8 c = *p++;

		SIFT_INVARIANT(e->len < sizeof(e->term), "sift: invalid term in document sort");
		e->term[e->len] = c == 1 ? *p++ - 1 : c;
		e->len++;
	}
	p++;
	memcpy(&pos, p, sizeof(pos));
	p += sizeof(pos);
	memcpy(&count, p, sizeof(count));
	p += sizeof(count);
	memcpy(&step, p, sizeof(step));
	p += sizeof(step);
	e->step = pg_ntoh32(step);
	e->positioned = *p != 0;
	e->pos = pg_ntoh32(pos);
	e->count = pg_ntoh32(count);
	return true;
}

typedef struct DocumentTerm
{
	char name[SIFT_MAX_TERM_BYTES];
	int len;
	uint32 count;
	uint32 first;
	uint64 posbytes;
	bool positioned;
} DocumentTerm;

static DocumentTerm
get_term(DocumentSort *ds, BufFile *positions)
{
	Occurrence *e = &ds->event;
	DocumentTerm term = {.len = e->len, .first = e->pos, .positioned = e->positioned};
	uint32 last = e->pos;

	memcpy(term.name, e->term, e->len);
	do
	{
		uint8 gap[10];
		uint8 *end = gap;

		if (positions && term.positioned)
		{
			if (term.count)
				end = sift_put_varint(gap, e->pos - last - 1);
			if (end != gap)
			{
				BufFileWrite(positions, gap, end - gap);
				term.posbytes += end - gap;
			}
			if (e->count > 1)
			{
				uint8 bytes[BLCKSZ];
				int len = sift_put_varint(gap, e->step - 1) - gap;
				int room = sizeof(bytes) / len;
				int fill = Min(room, e->count - 1);

				for (int i = 0; i < fill; i++)
					memcpy(bytes + i * len, gap, len);
				for (uint32 n = e->count - 1; n > 0;)
				{
					int take = Min(n, fill);

					CHECK_FOR_INTERRUPTS();
					BufFileWrite(positions, bytes, take * len);
					term.posbytes += take * len;
					n -= take;
				}
			}
		}
		last = e->pos + (e->count - 1) * e->step;
		term.count += e->count;
	} while (get_event(ds) && e->len == term.len && memcmp(e->term, term.name, term.len) == 0);
	return term;
}

static int
term_field(const DocumentTerm *term, int fields)
{
	unsigned char c = term->name[0];

	return SIFT_FIELD_TERM(c, fields) ? c - SIFT_FIELD_BASE : -1;
}

static void
document_fields(DocumentSort *ds, int fields, uint16 *fdl)
{
	if (!fields)
		return;
	while (ds->event.len)
	{
		DocumentTerm term = get_term(ds, NULL);
		int field = term_field(&term, fields);

		if (field >= 0 && term.len > 1 && term.name[1] != SIFT_PREFIX_SEP)
			fdl[field] = Min(fdl[field] + Min(term.count, (uint32) sift_limit(term_tf, SIFT_MAX_TF)),
							 (uint32) sift_limit(doc_length, SIFT_MAX_DL));
	}
	tuplesort_rescan(ds->sort);
	get_event(ds);
}

static void
document_put(RunIO *io, SiftRun *run, const DocumentTerm *term, SiftKey key, int dl, BufFile *pos)
{
	uint8 tf = Min(term->count, (uint32) sift_limit(term_tf, SIFT_MAX_TF));
	uint64 from;

	run_sample(io, term->name, term->len);
	io_varint(io, term->len);
	io_put(io, term->name, term->len);
	io_varint(io, 1);
	io_varint(io, term->positioned);
	io_varint(io, key << 1 | (tf > 1));
	if (tf > 1)
		io_put(io, &tf, 1);
	io_varint(io, dl);
	from = io_tell(io);
	if (term->positioned)
	{
		io_varint(io, (uint64) term->first << 1 | (term->count > 1));
		if (term->count > 1)
			io_varint(io, term->count - 2);
		if (term->posbytes > 0)
		{
			uint8 buf[BLCKSZ];

			SIFT_INVARIANT(BufFileSeek(pos, 0, 0, SEEK_SET) == 0, "sift: could not rewind build positions");
			for (uint64 left = term->posbytes; left > 0;)
			{
				int n = Min(left, sizeof(buf));

				CHECK_FOR_INTERRUPTS();
				BufFileReadExact(pos, buf, n);
				io_put(io, buf, n);
				left -= n;
			}
			SIFT_INVARIANT(BufFileSeek(pos, 0, 0, SEEK_SET) == 0, "sift: could not rewind build positions");
		}
	}
	runs_run_note_term(run, term->len, 1, io_tell(io) - from);
}

SiftRun *
sift_build_document_run(BuildState *bs, PageDoc *doc, const BuildText *source, const Datum *values, const bool *isnull)
{
	int fields = sift_analyzer_nfields(bs->an);
	uint16 fdl[SIFT_MAX_FIELDS] = {0};
	DocumentSort ds = {.sort = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false,
														DOCUMENT_SORT_KB, NULL, fields ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE)};
	uint32 dl = sift_build_text(bs, source, values, isnull, put_occurrence, &ds);

	if (doc->keyed)
	{
		char term[SIFT_UNIQUE_TERM_BYTES];

		sift_bm25_unique_term(doc->key, term);
		put_occurrence(&ds, term, sizeof(term), 0, false);
		dl = Max(dl, 1);
	}
	for (int i = 0; i < lengthof(ds.pending); i++)
		if (ds.pending[i].len)
			put_event(&ds, &ds.pending[i]);
	tuplesort_performsort(ds.sort);
	get_event(&ds);
	document_fields(&ds, fields, fdl);

	BufFile *pos = bs->positions ? BufFileCreateTemp(false) : NULL;
	SiftRun *run = run_new_home(bs->cxt, &bs->home, fields);
	RunIO io;
	SiftKey key = sift_key_from_tid(&doc->tid);
	int nterms = 0;

	io_init_write(&io, run, bs->budget);
	run->ndocs = 1;
	run->sum_dl = dl;
	io_varint(&io, run->ndocs);
	io_varint(&io, bs->positions);
	io_varint(&io, fields);
	io_varint(&io, bs->attr_layout);
	io_varint(&io, key);
	io_varint(&io, dl);
	for (int f = 0; f < fields; f++)
	{
		run->sum_fdl[f] = fdl[f];
		io_varint(&io, fdl[f]);
	}
	if (bs->attr_layout)
		io_put_attrs(&io, bs->attr_layout, doc->attrs, doc->nulls);
	while (ds.event.len)
	{
		DocumentTerm term = get_term(&ds, pos);
		int field = term_field(&term, fields);

		if (++nterms > sift_limit(doc_terms, SIFT_MAX_DOC_TERMS))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("sift: document has more than %llu distinct terms",
								   ULL(sift_limit(doc_terms, SIFT_MAX_DOC_TERMS))), errhint("Index smaller documents.")));
		document_put(&io, run, &term, key, field >= 0 ? fdl[field] : dl, pos);
		CHECK_FOR_INTERRUPTS();
	}
	MEM_SAMPLE();
	run_finish(run, &io);
	if (pos)
		BufFileClose(pos);
	tuplesort_end(ds.sort);
	return run;
}
