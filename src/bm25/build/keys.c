#include "bm25/build/native.h"

#include "catalog/pg_type_d.h"
#include "mb/pg_wchar.h"
#include "tsearch/ts_type.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

void
sift_build_datum_read(BuildDatum *src, int off, void *dst, int len)
{
	SIFT_INVARIANT(off >= 0 && off <= src->spool.len && len <= src->spool.len - off,
				   "sift: invalid native build key offset");
	if (src->flat)
	{
		memcpy(dst, src->flat + off, len);
		return;
	}
	for (char *p = dst; len > 0;)
	{
		int base = off - off % sizeof(src->pages[0].data);
		BuildDatumPage *page = NULL;

		for (int i = 0; i < lengthof(src->pages); i++)
			if (src->pages[i].off == base)
			{
				page = &src->pages[i];
				break;
			}
		if (!page)
		{
			page = &src->pages[src->next++ % lengthof(src->pages)];
			page->off = base;
			SIFT_INVARIANT(BufFileSeek(src->spool.file, 0, base, SEEK_SET) == 0,
						   "sift: could not seek in native build key");
			BufFileReadExact(src->spool.file, page->data, Min(sizeof(page->data), src->spool.len - base));
		}
		int n = Min(len, sizeof(page->data) - (off - base));

		memcpy(p, page->data + off - base, n);
		off += n;
		p += n;
		len -= n;
	}
}

static void
tsvector_lexeme(BuildText *out, BuildDatum *src, int off, int len)
{
	char raw[MAXSTRLEN];
	char escaped[2 * MAXSTRLEN + 2];
	char *p = escaped;

	sift_build_datum_read(src, off, raw, len);
	*p++ = '\'';
	for (int i = 0; i < len;)
	{
		int n = pg_mblen_range(raw + i, raw + len);

		if (n == 1 && (raw[i] == '\'' || raw[i] == '\\'))
			*p++ = raw[i];
		memcpy(p, raw + i, n);
		p += n;
		i += n;
	}
	*p++ = '\'';
	sift_build_text_write(out, escaped, p - escaped);
}

static void
tsvector_positions(BuildText *out, BuildDatum *src, int off)
{
	uint16 count;
	WordEntryPos positions[MAXNUMPOS];

	sift_build_datum_read(src, off, &count, sizeof(count));
	SIFT_INVARIANT(count <= lengthof(positions), "sift: invalid tsvector position count");
	sift_build_datum_read(src, off + sizeof(count), positions, count * sizeof(WordEntryPos));
	for (int i = 0; i < count; i++)
	{
		char str[8];
		int n = pg_snprintf(str, sizeof(str), "%c%u", i == 0 ? ':' : ',', WEP_GETPOS(positions[i]));
		int weight = WEP_GETWEIGHT(positions[i]);

		if (weight)
			str[n++] = 'D' - weight;
		sift_build_text_write(out, str, n);
	}
}

static void
write_tsvector(BuildText *out, BuildDatum *src)
{
	int32 count;

	sift_build_datum_read(src, 0, &count, sizeof(count));
	int data = sizeof(count) + count * sizeof(WordEntry);

	for (int i = 0; i < count; i++)
	{
		WordEntry word;

		CHECK_FOR_INTERRUPTS();
		sift_build_datum_read(src, sizeof(count) + i * sizeof(word), &word, sizeof(word));
		if (i)
			sift_build_text_write(out, " ", 1);
		tsvector_lexeme(out, src, data + word.pos, word.len);
		if (word.haspos)
			tsvector_positions(out, src, data + SHORTALIGN(word.pos + word.len));
	}
}

static void
write_native(BuildText *out, struct varlena *datum, Oid fn)
{
	BuildDatum src = {0};

	if (VARATT_IS_EXTERNAL(datum) || VARATT_IS_COMPRESSED(datum))
	{
		sift_build_varlena(&src.spool, datum);
		for (int i = 0; i < lengthof(src.pages); i++)
			src.pages[i].off = -1;
	}
	else
	{
		src.flat = (const uint8 *) VARDATA_ANY(datum);
		src.spool.len = VARSIZE_ANY_EXHDR(datum);
	}
	if (fn == F_JSONB_OUT)
		sift_build_jsonb(out, &src, datum);
	else
		write_tsvector(out, &src);
	MEM_SAMPLE();
	if (src.spool.file)
		BufFileClose(src.spool.file);
}

static void
output_too_large(BuildState *bs)
{
	ereport(ERROR,
			(errcode(ERRCODE_INSUFFICIENT_RESOURCES),
			 errmsg("a converted key of index \"%s\" exceeds its build memory budget", RelationGetRelationName(bs->index)),
			 errhint("Increase maintenance_work_mem.")));
}

static void
write_output(BuildState *bs, BuildText *out, FmgrInfo *fn, Datum value, bool *parked)
{
	MemoryContext scratch = AllocSetContextCreate(CurrentMemoryContext, "sift build key output", ALLOCSET_SMALL_SIZES);
	Size left = build_scan_left(bs);
	MemoryContext old = MemoryContextSwitchTo(scratch);
	char *str = OutputFunctionCall(fn, value);
	Size space = GetMemoryChunkSpace(str);

	MemoryContextSwitchTo(old);
	MEM_SAMPLE();
	if (space > bs->scan_budget)
		output_too_large(bs);
	sift_build_text_write(out, str, strlen(str));
	MemoryContextDelete(scratch);
	if (space > left)
	{
		if (!*parked)
			*parked = build_key_room(bs, space);
		if (space > build_scan_left(bs))
			output_too_large(bs);
	}
}

Size
sift_build_key_space(Relation index)
{
	TupleDesc desc = RelationGetDescr(index);

	/* JSON numeric output can hold 131072 integer and 16383 fractional digits plus the packed digits. */
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (getBaseType(TupleDescAttr(desc, i)->atttypid) == JSONBOID)
			return 256 * 1024;
	return 12 * BLCKSZ;
}

void
sift_build_key_text(BuildState *bs, BuildText *out, const Datum *values, const bool *isnull)
{
	int n = IndexRelationGetNumberOfKeyAttributes(bs->index);
	bool parked = build_key_room(bs, bs->key_space);

	for (int i = 0; i < n; i++)
	{
		FmgrInfo *fn = &bs->keys.out[i];

		if (i)
			sift_build_text_write(out, &(char) {SIFT_FIELD_SEP}, 1);
		if (isnull[i])
			continue;
		if (!OidIsValid(fn->fn_oid) || fn->fn_oid == F_TEXTOUT || fn->fn_oid == F_VARCHAROUT)
			sift_build_varlena(out, sift_build_datum(values[i]));
		else if (fn->fn_oid == F_JSONB_OUT || fn->fn_oid == F_TSVECTOROUT)
			write_native(out, sift_build_datum(values[i]), fn->fn_oid);
		else
			write_output(bs, out, fn, values[i], &parked);
	}
	if (parked)
		sift_inv_unpark(bs->inv);
}
