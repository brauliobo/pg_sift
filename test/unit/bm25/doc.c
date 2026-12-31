/*
 * test/unit/bm25/doc.c - the document of a row of several key columns (bm25/doc.c): it is allocated once, at its length, and the columns' own texts (detoasted copies,
 * output function results) are freed as they are copied, so that the call leaves no copy of a column; a document past what a text holds fails before any copy; the key term
 * of a UNIQUE index joins a doc that has no terms (the analyzer's array is NULL then) without touching it.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "catalog/pg_type_d.h"

#include "bm25/ffi.h"
#include "core/cpu.h"
#include "postgres/callbacks/rt.h"

#define COL_BYTES	(1024 * 1024)

SiftCpu		sift_cpu;

static bool fake_toast = true;

/* A detoasted column is a copy: what a wide column out of line gives */
struct varlena *
pg_detoast_datum_packed(struct varlena *datum)
{
	struct varlena *copy;

	if (!fake_toast)
		return datum;
	copy = palloc(VARSIZE(datum));
	memcpy(copy, datum, VARSIZE(datum));
	return copy;
}

text *
cstring_to_text_with_len(const char *s, int len)
{
	text	   *t = palloc(VARHDRSZ + len);

	SET_VARSIZE(t, VARHDRSZ + len);
	memcpy(VARDATA(t), s, len);
	return t;
}

static text *
column(char c, Size len)
{
	text	   *t = malloc(VARHDRSZ + len);

	SET_VARSIZE(t, VARHDRSZ + len);
	memset(VARDATA(t), c, len);
	return t;
}

static RelationData rel;
static FormData_pg_index idx;
static FormData_pg_class cls;
static Oid collations[2];

static void
two_columns(void)
{
	static const struct TupleDescData shape = {.natts = 2};

	idx.indnkeyatts = 2;
	strcpy(NameStr(cls.relname), "doc_idx");
	rel.rd_index = &idx;
	rel.rd_rel = &cls;
	rel.rd_indcollation = collations;
	rel.rd_att = calloc(1, TupleDescSize(&shape));
	rel.rd_att->natts = shape.natts;
	TupleDescAttr(rel.rd_att, 0)->atttypid = TupleDescAttr(rel.rd_att, 1)->atttypid = TEXTOID;
}

static void
leaves_no_column_copy(void)
{
	Datum		values[2] = {PointerGetDatum(column('a', COL_BYTES)), PointerGetDatum(column('b', COL_BYTES))};
	bool		isnull[2] = {false, false};
	size_t		before = pgshim_live_bytes();
	text	   *doc = sift_bm25_assemble_doc(&rel, values, isnull, CurrentMemoryContext);

	SIFT_CHECKF(VARSIZE_ANY_EXHDR(doc) == 2 * COL_BYTES + 1, "the doc holds %zu bytes", (size_t) VARSIZE_ANY_EXHDR(doc));
	SIFT_CHECKF(VARDATA(doc)[COL_BYTES] == SIFT_FIELD_SEP && VARDATA(doc)[COL_BYTES + 1] == 'b', "the sections of the doc");
	SIFT_CHECKF(pgshim_live_bytes() - before < VARSIZE(doc) + 1024, "the call left %zu bytes for a doc of %zu",
				pgshim_live_bytes() - before, (size_t) VARSIZE(doc));
	pfree(doc);
	free(DatumGetPointer(values[0]));
	free(DatumGetPointer(values[1]));
}

static void
build_past_a_text(void *arg)
{
	static uint32 header[4];
	text	   *huge = (text *) header;
	Datum		values[2] = {PointerGetDatum(huge), PointerGetDatum(huge)};
	bool		isnull[2] = {false, false};

	SET_VARSIZE(huge, MaxAllocSize / 2 + VARHDRSZ);
	fake_toast = false;
	sift_bm25_assemble_doc(&rel, values, isnull, CurrentMemoryContext);
}

int
main(void)
{
	two_columns();
	leaves_no_column_copy();
	SIFT_CHECKF(!pgshim_try(build_past_a_text, NULL) && pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED &&
				strstr(pgshim_errmsg, "more than a text holds") != NULL, "a doc past 1 GB fails before a copy: %s", pgshim_errmsg);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftCatalog *sift_catalog(void) { pgshim_unreached("sift_catalog"); }
void sift_pacer_note_foreground(int64 n) { (void) n; }
SiftSegHeaderData *
sift_seg_read_header(Relation i, const SiftSegEntry *e)
{
	(void) i;
	(void) e;
	pgshim_unreached("sift_seg_read_header");
	return NULL;
}
void sift_f2i_pg_col_meta_read_now_try(void) { pgshim_unreached("sift_f2i_pg_col_meta_read_now_try"); }
SiftMaintEnq
sift_maint_enqueue_here(const SiftMaintReq *r)
{
	(void) r;
	pgshim_unreached("sift_maint_enqueue_here");
	return (SiftMaintEnq) {0};
}
bool
sift_maint_register_worker_oid(Oid o, SiftWorkerKind k, const char *s)
{
	(void) o;
	(void) k;
	(void) s;
	pgshim_unreached("sift_maint_register_worker_oid");
	return false;
}
