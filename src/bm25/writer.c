/*
 * bm25/writer.c - the segment writer: docmap, terms, header and directory entry (bm25/segment/segment.h).
 */
#include "core/host.h"

#include "core/f1/live/live.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"

#ifdef SIFT_TESTING
int			sift_test_segfmt = 0;
#endif

typedef struct SiftAttrInput
{
	SiftSpool  *rows;
	int64		lo;
	int64		hi;
	bool		unknown;
} SiftAttrInput;

struct SiftSegmentWriter
{
	SiftWriteTarget *wt;
	uint64		gen;
	MemoryContext mcxt;
	SiftStreamWriter *sw;
	SiftScoreRef ref;
	SiftWriteProgress progress;
	void	   *progress_arg;
	uint64		reported_docs;
	uint64		ndocs;
	uint64		sum_dl;
	SiftKey		last;
	bool		positions;
	Size		spool_bytes;	/* the memory from which a term is staged in files (sift_segw_spool), 0 = never */
	/* SB being accumulated */
	uint32		sb;
	uint32		sb_ndocs;
	uint16		sb_maxdl;
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	uint16		maxoff[SIFT_SB_PAGES];
	uint64	   *offmask;		/* [page][SIFT_OFFMASK_WORDS] */
	uint32		rowstart[SIFT_SB_PAGES];	/* where the row of each present page starts in dl and fdl */
	uint32		nslots;			/* the slots of the rows so far, ... */
	uint32		slotcap;		/* ... and of dl and of each field of fdl */
	uint16	   *dl;				/* the rows of the present pages one after the other */
	SiftDocSBRef *sbdir;
	uint32		nsb;
	uint32		maxsb;
	/* format 2: the live rows of every SB, spooled, and where each present region ends */
	int			fmt;
	SiftSpool  *liverows;
	SiftLive2RegionRef *reg;
	uint32		nreg;
	uint32		maxreg;
	/* the INCLUDE columns (SIFT_SEGFMT_ATTR): the values of the SB being accumulated, and the records of the SBs flushed, spooled until the docmap ends */
	SiftAttrSrc attr;
	SiftSpoolPool pool;			/* the writer's share of the budget: its SB buffers and every spool of a section written out of order */
	SiftSpoolArena *arena;
	SiftAttrInput ain[SIFT_ATTR_MAXCOLS];
	SiftSpool  *arecs[SIFT_ATTR_MAXCOLS];	/* the records of each column */
	uint64		arec_len[SIFT_ATTR_MAXCOLS];
	SiftAttrDirEntry *adir;			/* [SB][col] */
	/* the length of each field of every doc (SIFT_SEGFMT_FIELDDL): the rows of the SB being accumulated, the records of the SBs flushed (SB by SB, field by field) and where they are */
	int			nf;
	uint16	   *fdl;			/* [field][slotcap]: the rows as dl's */
	SiftSpool  *frecs;
	uint64		frec_len;
	SiftFieldDlRef *fdir;		/* [SB][field] */
	SiftFieldDlTrailer ft;
	/* terms */
	SiftPostingWriter *pw;
	SiftDictWriter *dw;
	char		term[SIFT_MAX_TERM_BYTES];
	int			termlen;
	SiftEmitTerm emit;
	void	   *emit_arg;
#ifdef SIFT_TESTING
	uint64		postings;
#endif
	/* a writer of a range of the terms (sift_segw_begin_range): the dictionary entries go to this file instead of dw */
	SiftSpool  *ent;
	uint64		nterms;
	bool		external_fst;
	SiftSegHeaderData hdr;		/* last: it ends in a flexible array */
};

#define OFFMASK_BYTES	((Size) SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64))

/* The bytes of dl and of the fields of fdl at cap slots each */
static Size
slot_bytes(const SiftSegmentWriter *w, uint32 cap)
{
	return (Size) (1 + w->nf) * cap * sizeof(uint16);
}

void
sift_segw_track(SiftSegmentWriter *w, SiftWriteProgress progress, void *arg)
{
	w->progress = progress;
	w->progress_arg = arg;
}

static void
report_write(SiftSegmentWriter *w)
{
	if (w->progress)
		w->progress(w->progress_arg, w->ndocs);
}

static void
sw_pad4(SiftStreamWriter *sw)
{
	sift_sw_write(sw, "\0\0\0", ALIGN4(sift_sw_tell(sw)) - sift_sw_tell(sw));
}

static int
write_segfmt(bool f21)
{
	int			fmt = f21 ? SIFT_SEGFMT_F21 : SIFT_WRITE_SEGFMT;

#ifdef SIFT_TESTING
	if (sift_test_segfmt > 0)
		fmt = Min(sift_test_segfmt, SIFT_WRITE_SEGFMT);
#endif
	return fmt;
}

SiftSegmentWriter *
sift_segw_begin(SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftSegmentWriter *w = palloc0(sizeof(SiftSegmentWriter));

	w->wt = wt;
	w->gen = gen;
	w->fmt = write_segfmt(sift_wt_bm25_f21(wt));
	w->mcxt = mcxt;
	w->ref = *ref;
	w->positions = positions;
	w->pool.budget = sift_merge_writer_bytes(budget);
	w->sw = sift_sw_begin(wt, gen);
	w->offmask = palloc0(OFFMASK_BYTES);
	w->slotcap = MAXOFF;
	w->dl = palloc0(w->slotcap * sizeof(uint16));
	w->pool.used = OFFMASK_BYTES + slot_bytes(w, w->slotcap);
	w->maxsb = 64;
	w->sbdir = palloc(w->maxsb * sizeof(SiftDocSBRef));
	if (w->fmt >= SIFT_SEGFMT_LIVEROWS)
	{
		w->liverows = sift_spool_pool(&w->pool);
		w->maxreg = 64;
		w->reg = palloc(w->maxreg * sizeof(*w->reg));
	}
	w->termlen = -1;
	MemoryContextSwitchTo(old);
	return w;
}

void
sift_segw_spool(SiftSegmentWriter *w, Size term_bytes)
{
	w->spool_bytes = term_bytes;
}

/*
 * The region of the SB being flushed in the LIVE rows: the live offsets of its present pages, all live for now, as wide as the
 * widest page needs (np rows of om)
 */
static void
write_region(SiftSegmentWriter *w, const uint64 *om, int np)
{
	SiftLive2RegionData r = {.np = np};
	uint32		idx = w->sb - w->hdr.sb_lo;
	int			nw = 1,
				k = 0;

	for (int p = 0; p < SIFT_SB_PAGES; p++)
		nw = Max(nw, (w->maxoff[p] + 63) / 64);
	r.w = nw * sizeof(uint64);
	memcpy(r.pages, w->pagemask, sizeof(r.pages));
	if (w->nreg == w->maxreg)
	{
		w->maxreg *= 2;
		/* check-memory: allow at most one region per superblock of a relation. */
		SIFT_REGROW_HUGE_IN(w->mcxt, w->reg, (Size) w->maxreg * sizeof(*w->reg));
	}
	w->reg[w->nreg] = (SiftLive2RegionRef) {.after = idx + 1,
		.end = (w->nreg ? w->reg[w->nreg - 1].end : 0) + sizeof(r) + (uint64) np * r.w};
	w->nreg++;
	sift_spool_write(w->liverows, &r, sizeof(r));
	for (; k < np; k++)
		sift_spool_write(w->liverows, om + SIFT_OFFMASK_WORDS * k, r.w);
}

/* STOR[STOR-BM25-07]: DOCMAP per-SB dl_code (1 doc dl>255 doubles 256-pg SB dl rows to 16b; v7 per-page) */
static int
dl_code(const SiftSegmentWriter *w, uint16 maxdl)
{
	if (w->fmt < SIFT_SEGFMT_PACKED || maxdl > 255)
		return 0;
	return maxdl > 15 ? 1 : 2;
}

/* The row of n slots in the width of code, little endian, a byte at least: dl itself for code 0, else buf (SIFT_MAX_OFFSET bytes) */
static const uint8 *
dl_row_bytes(const uint16 *dl, int n, int code, uint8 *buf, int *len)
{
	int			bits = SIFT_DL_CODE_BITS(code);

	*len = SIFT_DL_ROW_BYTES(code, n);
	if (code == 0)
		return (const uint8 *) dl;
	memset(buf, 0, *len);
	for (int i = 0; i < n; i++)
		buf[i * bits / 8] |= dl[i] << (i * bits % 8);
	return buf;
}

static void
write_dl_row(SiftStreamWriter *sw, const uint16 *dl, int n, int code)
{
	uint8		buf[SIFT_MAX_OFFSET];
	int			len;
	const uint8 *row = dl_row_bytes(dl, n, code, buf, &len);

	sift_sw_write(sw, row, len);
}

void
sift_segw_fields(SiftSegmentWriter *w, int nfields)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);

	SIFT_INVARIANT(w->ndocs == 0 && nfields > 0 && nfields <= SIFT_MAX_FIELDS, "sift: field lengths after the first doc, or %d of them", nfields);
#ifdef SIFT_TESTING
	if (sift_test_segfmt > 0 && sift_test_segfmt < SIFT_SEGFMT_FIELDDL)
	{
		MemoryContextSwitchTo(old);
		return;					/* the test writes a format that has none */
	}
#endif
	w->nf = nfields;
	w->fmt = Max(w->fmt, SIFT_SEGFMT_FIELDLIVE);
#ifdef SIFT_TESTING
	if (sift_test_segfmt > 0)
		w->fmt = Min(w->fmt, sift_test_segfmt);
#endif
	w->fdl = palloc0((Size) nfields * w->slotcap * sizeof(uint16));
	w->pool.used += (Size) nfields * w->slotcap * sizeof(uint16);
	w->frecs = sift_spool_pool(&w->pool);
	w->fdir = palloc((Size) w->maxsb * nfields * sizeof(SiftFieldDlRef));
	w->ft = (SiftFieldDlTrailer) {.magic = SIFT_FIELDDL_MAGIC,.nfields = nfields};
	MemoryContextSwitchTo(old);
}

/* The records of the field lengths of the SB being flushed, one per field: the rows of its present pages in the width its longest length needs (w->nsb is the SB's index) */
static void
flush_fields(SiftSegmentWriter *w)
{
	for (int f = 0; f < w->nf; f++)
	{
		SiftFieldDlRef ref = {.off = w->frec_len};
		uint16		maxdl = 0;

		for (int p = 0; p < SIFT_SB_PAGES; p++)
			for (int s = 0; w->pagemask[p / 64] >> (p % 64) & 1 && s < w->maxoff[p]; s++)
				maxdl = Max(maxdl, w->fdl[(Size) f * w->slotcap + w->rowstart[p] + s]);
		if (maxdl > 0)
			ref.dlcode = dl_code(w, maxdl);
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			uint16	   *row = w->fdl + (Size) f * w->slotcap + w->rowstart[p];
			uint8		buf[SIFT_MAX_OFFSET];
			int			len;
			const uint8 *bytes;

			if (!(w->pagemask[p / 64] >> (p % 64) & 1))
				continue;
			if (maxdl > 0)
			{
				bytes = dl_row_bytes(row, w->maxoff[p], ref.dlcode, buf, &len);
				sift_spool_write(w->frecs, bytes, len);
				ref.len += len;
			}
		}
		w->frec_len += ref.len;
		w->fdir[(Size) w->nsb * w->nf + f] = ref;
	}
}

void
sift_segw_use_arena(SiftSegmentWriter *w, SiftSpoolArena *arena)
{
	w->arena = arena;
}

static SiftSpool *
attr_spool(SiftSegmentWriter *w)
{
	return w->arena ? sift_spool_shared(w->arena, NULL, NULL) : sift_spool_pool(&w->pool);
}

void
sift_segw_attrs(SiftSegmentWriter *w, const SiftAttrSrc *src)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);

	SIFT_INVARIANT(w->ndocs == 0 && src->ncols > 0 && src->ncols <= SIFT_ATTR_MAXCOLS, "sift: INCLUDE columns after the first doc, or %d of them", src->ncols);
	w->attr = *src;
	w->fmt = Max(w->fmt, SIFT_SEGFMT_ATTR);
	for (int c = 0; c < src->ncols; c++)
		w->arecs[c] = attr_spool(w);
	w->adir = palloc((Size) w->maxsb * src->ncols * sizeof(SiftAttrDirEntry));
	MemoryContextSwitchTo(old);
}

void
sift_segw_captured_attrs(SiftSegmentWriter *w, uint16 layout)
{
	SiftAttrSrc src = {.ncols = SIFT_ATTR_COLS(layout)};

	for (int c = 0; c < src.ncols; c++)
		src.intlike[c] = (SIFT_ATTR_INTLIKE(layout) & (1 << c)) != 0;
	sift_segw_attrs(w, &src);
}

/* Bits a code of up to max needs */
static int
code_bits(uint64 max)
{
	return max == 0 ? 1 : 64 - __builtin_clzll(max);
}

static void
take_attr(SiftSegmentWriter *w, int col, int64 value, uint8 state)
{
	SiftAttrInput *in = &w->ain[col];
	char		row[sizeof(value) + 1];

	if (in->rows == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(w->mcxt);

		in->rows = attr_spool(w);
		MemoryContextSwitchTo(old);
		in->lo = PG_INT64_MAX;
		in->hi = PG_INT64_MIN;
		in->unknown = false;
	}
	if (state == SIFT_AV_VALUE)
	{
		in->lo = Min(in->lo, value);
		in->hi = Max(in->hi, value);
	}
	in->unknown |= state == SIFT_AV_UNKNOWN;
	memcpy(row, &value, sizeof(value));
	row[sizeof(value)] = state;
	sift_spool_write(in->rows, row, sizeof(row));
}

static void
fetch_attrs(SiftSegmentWriter *w)
{
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		OffsetNumber offs[MAXOFF];
		int64		vals[SIFT_ATTR_MAXCOLS * MAXOFF];
		uint8		st[SIFT_ATTR_MAXCOLS * MAXOFF];
		int			n = 0;

		if (!(w->pagemask[p / 64] & (1ULL << (p % 64))))
			continue;
		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		{
			uint64		m = w->offmask[p * SIFT_OFFMASK_WORDS + k];

			for (; m; m &= m - 1)
				offs[n++] = k * 64 + __builtin_ctzll(m) + 1;
		}
		w->attr.fetch(w->attr.arg, (w->sb << SIFT_SB_SHIFT) + p, offs, n, vals, st);
		for (int c = 0; c < w->attr.ncols; c++)
			for (int i = 0; w->attr.intlike[c] && i < n; i++)
				take_attr(w, c, vals[c * n + i], st[c * n + i]);
	}
}

static SiftAttrColHdr
attr_header(const SiftAttrInput *in)
{
	bool		any = in->lo <= in->hi;
	uint64		span = (uint64) in->hi - (uint64) in->lo;
	SiftAttrColHdr hdr = {.flags = in->unknown ? 0 : SIFT_ATTR_NOUNK, .base = any ? in->lo : 0};

	if (any && span >= (UINT64CONST(1) << SIFT_ATTR_MAXWIDTH) - 2)
	{
		hdr.width = SIFT_ATTR_RAW;
		hdr.unk = (uint64) in->hi;
	}
	else
	{
		hdr.unk = any ? span + 2 : 1;
		hdr.width = code_bits(hdr.unk);
	}
	return hdr;
}

static void
write_attr_page(SiftSpool *out, SiftSpool *in, const SiftAttrColHdr *hdr, const uint64 *mask, int maxoff)
{
	uint8		row[MAXOFF * (sizeof(int64) + 1) + sizeof(uint64)];
	Size		len = ATTR_ROW_BYTES(maxoff, hdr->width);

	memset(row, 0, len + sizeof(uint64));
	for (int s = 0; s < maxoff; s++)
	{
		uint8		raw[sizeof(int64) + 1];
		int64		v;
		uint8		st;
		uint64		code,
					bit = (uint64) s * hdr->width;

		if (!(mask[s / 64] >> (s % 64) & 1))
			continue;
		sift_spool_read(in, raw, sizeof(raw));
		memcpy(&v, raw, sizeof(v));
		st = raw[sizeof(v)];
		if (hdr->width == SIFT_ATTR_RAW)
		{
			if (st == SIFT_AV_VALUE)
				memcpy(row + s * sizeof(v), &v, sizeof(v));
			row[maxoff * sizeof(v) + s] = st;
			continue;
		}
		code = st == SIFT_AV_NULL ? 0 : st == SIFT_AV_UNKNOWN ? hdr->unk : (uint64) v - (uint64) hdr->base + 1;
		code <<= bit & 7;
		for (int k = 0; k < 8 && code >> (8 * k); k++)
			row[(bit >> 3) + k] |= (uint8) (code >> (8 * k));
	}
	sift_spool_write(out, row, len);
}

static void
flush_attr(SiftSegmentWriter *w)
{
	if (w->attr.fetch)
		fetch_attrs(w);
	for (int c = 0; c < w->attr.ncols; c++)
	{
		SiftAttrInput *in = &w->ain[c];
		SiftSpool  *out = w->arecs[c];
		SiftAttrColHdr hdr = w->attr.intlike[c] ? attr_header(in) : (SiftAttrColHdr) {.flags = SIFT_ATTR_NOROWS};
		uint64		start = sift_spool_len(out);
		Size		total;

		sift_spool_write(out, &hdr, sizeof(hdr));
		if (w->attr.intlike[c])
		{
			sift_spool_rewind(in->rows);
			for (int p = 0; p < SIFT_SB_PAGES; p++)
				if (w->maxoff[p])
					write_attr_page(out, in->rows, &hdr, w->offmask + p * SIFT_OFFMASK_WORDS, w->maxoff[p]);
			sift_spool_close(in->rows);
			in->rows = NULL;
		}
		total = sift_spool_len(out) - start;
		w->adir[(Size) w->nsb * w->attr.ncols + c] = (SiftAttrDirEntry) {{start, (uint32) total, 0}, hdr};
		sift_spool_write(out, "\0\0\0", ALIGN4(total) - total);
		w->arec_len[c] = sift_spool_len(out);
	}
}

static void
flush_sb(SiftSegmentWriter *w)
{
	uint64	   *om;
	uint8	   *chunk;
	uint32		hdr[2];
	int			np = 0,
				code = dl_code(w, w->sb_maxdl);

	if (w->sb_ndocs == 0)
		return;
	om = palloc(SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64));
	for (int p = 0; p < SIFT_SB_PAGES; p++)
		if (w->pagemask[p / 64] & (1ULL << (p % 64)))
			memcpy(om + SIFT_OFFMASK_WORDS * np++, w->offmask + SIFT_OFFMASK_WORDS * p,
				   SIFT_OFFMASK_WORDS * sizeof(uint64));
	if (w->liverows)
		write_region(w, om, np);
	hdr[0] = w->sb_ndocs | (uint32) code << SIFT_DL_CODE_SHIFT;
	hdr[1] = sift_chunk_encode(w->pagemask, om, SIFT_CT_AUTO, NULL);
	chunk = palloc(hdr[1]);
	sift_chunk_encode(w->pagemask, om, SIFT_CT_AUTO, chunk);
	if (w->nsb == w->maxsb)
	{
		w->maxsb *= 2;
		/* check-memory: allow at most one entry per superblock of a relation. */
		w->sbdir = repalloc_huge(w->sbdir, (Size) w->maxsb * sizeof(SiftDocSBRef));
		if (w->adir)
			/* check-memory: allow at most one entry per superblock and attribute column. */
			w->adir = repalloc_huge(w->adir, (Size) w->maxsb * w->attr.ncols * sizeof(SiftAttrDirEntry));
		if (w->fdir)
			/* check-memory: allow at most one entry per superblock and field. */
			w->fdir = repalloc_huge(w->fdir, (Size) w->maxsb * w->nf * sizeof(SiftFieldDlRef));
	}
	if (w->attr.ncols)
		flush_attr(w);
	if (w->nf)
		flush_fields(w);
	sw_pad4(w->sw);
	w->sbdir[w->nsb++] = (SiftDocSBRef) {w->sb, w->sb_ndocs, sift_sw_tell(w->sw)};
	sift_sw_write(w->sw, hdr, sizeof(hdr));
	sift_sw_write(w->sw, chunk, hdr[1]);
	sw_pad4(w->sw);
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		if (!(w->pagemask[p / 64] & (1ULL << (p % 64))))
			continue;
		write_dl_row(w->sw, w->dl + w->rowstart[p], w->maxoff[p], code);
		memset(w->offmask + p * SIFT_OFFMASK_WORDS, 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
		w->maxoff[p] = 0;
	}
	memset(w->pagemask, 0, sizeof(w->pagemask));
	memset(w->dl, 0, w->nslots * sizeof(uint16));
	for (int f = 0; f < w->nf; f++)
		memset(w->fdl + (Size) f * w->slotcap, 0, w->nslots * sizeof(uint16));
	w->nslots = 0;
	w->sb_ndocs = 0;
	w->sb_maxdl = 0;
	pfree(om);
	pfree(chunk);
}

/* Room in dl and fdl for the rows up to slot need, the new slots zero: what they hold grows with the docs of an SB, not with the rows an SB may have */
static void
reserve_slots(SiftSegmentWriter *w, uint32 need)
{
	uint32		cap = Max(need, 2 * w->slotcap);
	uint16	   *fdl;

	if (need <= w->slotcap)
		return;
	w->pool.used += slot_bytes(w, cap) - slot_bytes(w, w->slotcap);
	w->dl = repalloc(w->dl, cap * sizeof(uint16));
	memset(w->dl + w->slotcap, 0, (cap - w->slotcap) * sizeof(uint16));
	if (w->nf)
	{
		fdl = MemoryContextAllocZero(w->mcxt, (Size) w->nf * cap * sizeof(uint16));
		for (int f = 0; f < w->nf; f++)
			memcpy(fdl + (Size) f * cap, w->fdl + (Size) f * w->slotcap, w->nslots * sizeof(uint16));
		pfree(w->fdl);
		w->fdl = fdl;
	}
	w->slotcap = cap;
}

void
sift_segw_add_docs_attrs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl,
						const int64 *values, const uint8 *nulls, int n)
{
	SIFT_INVARIANT(!w->pw, "sift: segment docs must be added before terms");
	SIFT_INVARIANT(w->nf == 0 || fdl != NULL, "sift: no field lengths for the docs of a segment of %d fields", w->nf);
	for (int i = 0; i < n; i++)
	{
		BlockNumber blk = sift_key_block(keys[i]);
		uint32		off = keys[i] & 0xFFFF,
					page = blk & (SIFT_SB_PAGES - 1);

		SIFT_INVARIANT(!((w->ndocs > 0 && keys[i] <= w->last) || off < 1 || off > MAXOFF), "sift: segment doc (%u,%u) dl %u out of order or invalid",
					   blk, off, dl[i]);
		if (sift_block_sb(blk) != w->sb)
		{
			flush_sb(w);
			w->sb = sift_block_sb(blk);
		}
		if (w->ndocs == 0)
			w->hdr.sb_lo = w->sb;
		if (!(w->pagemask[page / 64] & (1ULL << (page % 64))))
			w->rowstart[page] = w->nslots;
		reserve_slots(w, w->rowstart[page] + off);
		w->nslots = w->rowstart[page] + off;
		w->pagemask[page / 64] |= 1ULL << (page % 64);
		w->offmask[page * SIFT_OFFMASK_WORDS + (off - 1) / 64] |= 1ULL << ((off - 1) % 64);
		w->dl[w->nslots - 1] = dl[i];
		for (int f = 0; f < w->nf; f++)
		{
			w->fdl[(Size) f * w->slotcap + w->nslots - 1] = fdl[i * w->nf + f];
			w->ft.sum_dl[f] += fdl[i * w->nf + f];
			w->ft.ndocs_nz[f] += fdl[i * w->nf + f] > 0;
		}
		if (values)
			for (int c = 0; c < w->attr.ncols; c++)
				if (w->attr.intlike[c])
					take_attr(w, c, values[i * w->attr.ncols + c], (nulls[i] & (1 << c)) ? SIFT_AV_NULL : SIFT_AV_VALUE);
		w->maxoff[page] = Max(w->maxoff[page], off);
		w->sb_maxdl = Max(w->sb_maxdl, dl[i]);
		w->sb_ndocs++;
		w->ndocs++;
		w->sum_dl += dl[i];
		w->last = keys[i];
	}
	if (w->progress && w->ndocs - w->reported_docs >= 1024)
	{
		report_write(w);
		w->reported_docs = w->ndocs;
	}
}

void
sift_segw_add_docs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n)
{
	sift_segw_add_docs_attrs(w, keys, dl, fdl, NULL, NULL, n);
}

static void
postw_open(SiftSegmentWriter *w)
{
	w->pw = sift_postw_begin(w->sw, &w->ref, w->mcxt);
	if (w->spool_bytes)
		sift_postw_spool(w->pw, w->spool_bytes);
	if (w->fmt >= SIFT_SEGFMT_PACKED)
		sift_postw_pack(w->pw);
	if (w->fmt >= SIFT_SEGFMT_POSBLK)
		sift_postw_posblk(w->pw);
	if (w->fmt >= SIFT_SEGFMT_F21)
		sift_postw_f21(w->pw);
}

/* Appends the spooled records of one kind to the stream, where the directory entries that point into them (ref, each of stride bytes) get their offsets */
static void
copy_records(SiftSegmentWriter *w, SiftSpool *records, uint64 *start, uint64 len)
{
	sift_sw_write_spool(w->sw, records);
	*start += len;
}

/* The end of DOCMAP of format 5 and later: the directory of the SBs, then the INCLUDE and field records' directories and the field trailer, then recs_end, the INCLUDE columns and the SBs */
static void
write_trailer(SiftSegmentWriter *w)
{
	uint64		recs_end = sift_sw_tell(w->sw),
				start = recs_end;
	uint32		nc = w->attr.ncols,
				colflags = (nc ? nc | SIFT_ATTR_ZONES : 0) | (w->fmt >= SIFT_SEGFMT_F21 && w->nf > 0 ? SIFT_ATTR_HAS_FIELDDL : 0);

	for (uint32 c = 0; c < nc; c++)
	{
		copy_records(w, w->arecs[c], &start, w->arec_len[c]);
		w->arecs[c] = NULL;
		for (uint32 i = 0; i < w->nsb; i++)
			w->adir[(Size) i * nc + c].ref.off += start - w->arec_len[c];
	}
	if (w->nf)
	{
		copy_records(w, w->frecs, &start, w->frec_len);
		w->frecs = NULL;
		sw_pad4(w->sw);
		for (Size i = 0; i < (Size) w->nsb * w->nf; i++)
			w->fdir[i].off += start - w->frec_len;
	}
	sift_sw_write(w->sw, w->sbdir, (Size) w->nsb * sizeof(SiftDocSBRef));
	if (nc)
		sift_sw_write(w->sw, w->adir, (Size) w->nsb * nc * sizeof(SiftAttrDirEntry));
	if (w->nf)
	{
		w->ft.fdir_off = sift_sw_tell(w->sw);
		sift_sw_write(w->sw, w->fdir, (Size) w->nsb * w->nf * sizeof(SiftFieldDlRef));
		sift_sw_write(w->sw, &w->ft, sizeof(w->ft));
	}
	sift_sw_write(w->sw, &recs_end, sizeof(uint64));
	sift_sw_write(w->sw, &colflags, sizeof(uint32));
	sift_sw_write(w->sw, &w->nsb, sizeof(uint32));
}

SiftScoreRef
sift_segw_score_ref(const SiftSegmentWriter *w)
{
	SiftScoreRef ref = w->ref;

	ref.avgdl = (float4) ((double) w->sum_dl / w->ndocs);
	for (int f = 0; w->fmt >= SIFT_SEGFMT_FIELDLIVE && f < w->nf; f++)
		ref.avgdl_ref[f] = (float4) ((double) w->ft.sum_dl[f] / w->ndocs);
	return ref;
}

void
sift_segw_finish_docs(SiftSegmentWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);

	SIFT_INVARIANT(w->ndocs != 0, "sift: segment terms without docs");
	flush_sb(w);
	w->hdr.sb_hi = w->sb;
	sw_pad4(w->sw);
	if (w->fmt >= SIFT_SEGFMT_ATTR)
		write_trailer(w);
	else
	{
		sift_sw_write(w->sw, w->sbdir, (Size) w->nsb * sizeof(SiftDocSBRef));
		sift_sw_write(w->sw, &w->nsb, sizeof(uint32));
	}
	report_write(w);
	w->hdr.sections[SIFT_SEC_DOCMAP].len = sift_sw_tell(w->sw);
	w->hdr.sections[SIFT_SEC_POSTINGS].off = sift_sw_tell(w->sw);
	w->ref = sift_segw_score_ref(w);
	w->pool.used -= OFFMASK_BYTES + slot_bytes(w, w->slotcap);
	pfree(w->offmask);
	w->offmask = NULL;
	pfree(w->dl);
	if (w->fdl)
		pfree(w->fdl);
	MemoryContextSwitchTo(old);
}

static void
start_terms(SiftSegmentWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);

	if (w->offmask)
		sift_segw_finish_docs(w);
	postw_open(w);
	w->dw = sift_dict_writer_begin_fmt(w->sw, w->fmt >= SIFT_SEGFMT_PACKED, w->fmt >= SIFT_SEGFMT_POSBLK,
									   w->fmt >= SIFT_SEGFMT_F21, &w->pool, w->arena);
	if (w->external_fst)
		sift_dict_writer_external_fst(w->dw);
	MemoryContextSwitchTo(old);
}

SiftPostingWriter *
sift_segw_begin_term(SiftSegmentWriter *w, const char *term, int len)
{
	if (w->pw == NULL && (w->ent || w->emit))
		postw_open(w);
	else if (w->pw == NULL)
		start_terms(w);
	SIFT_INVARIANT(len >= 1 && len <= SIFT_MAX_TERM_BYTES, "sift: term of %d bytes", len);
	sift_postw_field(w->pw, SIFT_FIELD_TERM(term[0], SIFT_MAX_FIELDS) ? (unsigned char) term[0] - SIFT_FIELD_BASE : -1);
	memcpy(w->term, term, len);
	w->termlen = len;
	return w->pw;
}

static void
emit_term_header(void *arg, const SiftTermInfo *info)
{
	SiftSegmentWriter *w = arg;

	w->emit(w->emit_arg, w->term, w->termlen, info);
}

void
sift_segw_end_term(SiftSegmentWriter *w)
{
	SiftTermInfo info;

	if (w->emit)
	{
		sift_postw_emit_term(w->pw, emit_term_header, w);
		return;
	}
	sift_postw_end_term(w->pw, &info);
#ifdef SIFT_TESTING
	w->postings += info.df;
#endif
	if (w->ent)
	{
		uint8		len = w->termlen;

		sift_spool_write(w->ent, &len, 1);
		sift_spool_write(w->ent, w->term, len);
		sift_spool_write(w->ent, &info, sizeof(info));
		if ((info.flags & SIFT_TERM_INLINE) && (info.flags & SIFT_TERM_POS))
			sift_spool_write(w->ent, info.inline_pos, info.pos_len);
		w->nterms++;
		return;
	}
	sift_dict_add(w->dw, w->term, w->termlen, &info);
	if ((++w->nterms & 1023) == 0)
		report_write(w);
}

static SiftSegmentWriter *
begin_range(const SiftScoreRef *ref, MemoryContext mcxt, bool f21)
{
	SiftSegmentWriter *w = MemoryContextAllocZero(mcxt, sizeof(SiftSegmentWriter));

	w->fmt = write_segfmt(f21);
	w->mcxt = mcxt;
	w->ref = *ref;
	w->termlen = -1;
	return w;
}

SiftSegmentWriter *
sift_segw_begin_range(SiftStreamWriter *post, SiftSpool *ent, const SiftScoreRef *ref, MemoryContext mcxt, bool f21)
{
	SiftSegmentWriter *w = begin_range(ref, mcxt, f21);

	w->sw = post;
	w->ent = ent;
	return w;
}

uint64
sift_segw_range_terms(const SiftSegmentWriter *w)
{
	return w->nterms;
}

#ifdef SIFT_TESTING
uint64
sift_segw_range_postings(const SiftSegmentWriter *w)
{
	return w->postings;
}
#endif

SiftSegmentWriter *
sift_segw_begin_emit(SiftStreamWriter *sw, SiftEmitTerm emit, void *arg, const SiftScoreRef *ref, MemoryContext mcxt, bool f21)
{
	SiftSegmentWriter *w = begin_range(ref, mcxt, f21);

	w->sw = sw;
	w->emit = emit;
	w->emit_arg = arg;
	return w;
}

void
sift_segw_receive_term(SiftSegmentWriter *w, const char *term, int len, SiftTermInfo *info, SiftReadTerm read, void *arg)
{
	uint8		buf[4096];

	if (w->pw == NULL)
		start_terms(w);
	if (info->flags & SIFT_TERM_INLINE)
	{
		info->inline_pos = buf;
		if (info->flags & SIFT_TERM_POS)
		{
			SIFT_INVARIANT(info->pos_len <= sizeof(buf), "sift: oversized inline posting positions");
			read(arg, buf, info->pos_len);
		}
	}
	else
	{
		sw_pad4(w->sw);
		info->post_off = sift_sw_tell(w->sw);
		for (uint64 left = info->post_len; left > 0;)
		{
			Size		n = Min(left, sizeof(buf));

			read(arg, buf, n);
			sift_sw_write(w->sw, buf, n);
			left -= n;
		}
	}
	sift_dict_add(w->dw, term, len, info);
	if ((++w->nterms & 1023) == 0)
		report_write(w);
}

void
sift_segw_external_fst(SiftSegmentWriter *w)
{
	if (w->fmt >= SIFT_SEGFMT_F21)
		w->external_fst = true;
}

void
sift_segw_adopt_fst(SiftSegmentWriter *w, SiftSpool *sp, uint64 estimate)
{
	sift_dict_writer_adopt_fst(w->dw, sp, estimate);
}

int
sift_segw_range_entry(SiftSpool *ent, char *term, SiftTermInfo *info)
{
	uint8		len;

	sift_spool_read(ent, &len, 1);
	sift_spool_read(ent, term, len);
	sift_spool_read(ent, info, sizeof(*info));
	return len;
}

void
sift_segw_adopt_range(SiftSegmentWriter *w, SiftSpool *post, SiftSpool *ent, uint64 nterms, const SiftScoreRef *ref)
{
	uint64		base,
				post_len = sift_spool_len(post);
	uint8	   *pos = NULL;
	Size		poscap = 0;

	if (w->pw == NULL)
		start_terms(w);
	SIFT_INVARIANT(w->ref.avgdl == ref->avgdl && memcmp(w->ref.avgdl_ref, ref->avgdl_ref, sizeof(ref->avgdl_ref)) == 0,
				   "sift: the ranges of a segment have different average lengths than its documents");
	if (post_len > 0)
	{
		sift_sw_write(w->sw, "\0\0\0", ALIGN4(sift_sw_tell(w->sw)) - sift_sw_tell(w->sw));
		sift_sw_write_spool(w->sw, post);
	}
	else
		sift_spool_close(post);
	report_write(w);
	base = sift_sw_tell(w->sw) - post_len;
	sift_spool_rewind(ent);
	for (uint64 i = 0; i < nterms; i++)
	{
		SiftTermInfo info;
		char		term[SIFT_MAX_TERM_BYTES];
		int			len = sift_segw_range_entry(ent, term, &info);
		if (info.flags & SIFT_TERM_INLINE)
		{
			if (info.flags & SIFT_TERM_POS)
			{
				if (info.pos_len > poscap)
				{
					poscap = Max(info.pos_len, 256);
					SIFT_REGROW(pos, poscap);
				}
				sift_spool_read(ent, pos, info.pos_len);
			}
			info.inline_pos = pos;
		}
		else
			info.post_off += base;
		sift_dict_add(w->dw, term, len, &info);
	}
	if (pos)
		pfree(pos);
}

void
sift_segw_finish(SiftSegmentWriter *w, SiftSegEntry *entry)
{
	SiftExtent *ext;
	int			n;
	uint64		blocks;

	if (w->pw == NULL)
		start_terms(w);
	w->hdr.sections[SIFT_SEC_POSTINGS].len = sift_sw_tell(w->sw) - w->hdr.sections[SIFT_SEC_POSTINGS].off;
	report_write(w);
	sift_dict_writer_finish(w->dw, &w->hdr);
	report_write(w);
	ext = sift_sw_finish(w->sw, &n);
	if (w->liverows)
	{
		sift_live2_write(w->wt, w->gen, w->hdr.sb_hi - w->hdr.sb_lo + 1, sift_dict_writer_nslots(w->dw), w->reg, w->nreg, w->liverows,
						 w->fmt >= SIFT_SEGFMT_FIELDLIVE && w->nf > 0,
						 &w->hdr.live_first, &w->hdr.live_npages);
		pfree(w->reg);
		w->liverows = NULL;
	}
	else
		sift_live_write(w->wt, w->gen, w->hdr.sb_hi - w->hdr.sb_lo + 1, w->ndocs, &w->hdr.live_first, &w->hdr.live_npages);
	w->hdr.gen = w->gen;
	w->hdr.ndocs = w->ndocs;
	w->hdr.sum_dl = w->sum_dl;
	w->hdr.avgdl_ref = w->ref.avgdl;
	w->hdr.nextents = n;
	blocks = 1 + w->hdr.live_npages;
	for (int i = 0; i < n; i++)
		blocks += ext[i].nblocks;
	memset(entry, 0, sizeof(SiftSegEntry));
	entry->gen = w->gen;
	entry->kind = SIFT_SEG_IMMUTABLE;
	entry->format = w->fmt;
	entry->flags = w->positions ? SIFT_SEG_POSITIONS : 0;
	entry->header_blk = sift_wt_write_seghdr(w->wt, &w->hdr, ext, n, NULL, 0);
	entry->sb_lo = w->hdr.sb_lo;
	entry->sb_hi = w->hdr.sb_hi;
	entry->ndocs = w->ndocs;
	entry->sum_dl = w->sum_dl;
	entry->bytes = blocks * BLCKSZ;
	if (w->attr.close)
		w->attr.close(w->attr.arg);
}
