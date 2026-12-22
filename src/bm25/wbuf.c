/*
 * bm25/wbuf.c - write buffers: aminsert stages the doc records of a statement and appends them to one of SIFT_LANES lane chains of the active
 * segment, a page of docs in one generic WAL record. A full active segment is sealed in one directory
 * record and promoted to an immutable one by maintenance.
 *
 * Lock order: lane tail page, newly allocated page, header page (only when it
 * is free at once: core/f1/lane.h). Sealing takes lane tails one at a time. A doc that does not
 * fit the tail is split into pieces written while the tail is held (lock
 * coupling to the new page), so one doc is always adjacent in one lane.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "executor/executor.h"
#include "nodes/execnodes.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "tcop/utility.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "bm25/am.h"
#include "bm25/doc.h"
#include "core/dispatch.h"
#include "core/f1/lane.h"
#include "core/maint/int.h"
#include "core/quarantine/quarantine.h"
#include "core/maint/maint.h"
#include "bm25/wbuf.h"
#include "bm25/wbuf_int.h"

bool		sift_test_wbuf_narrow = false;

#define WBUF_SPLIT_ROOM	1024	/* a doc is split over pages rather than moved whole when the page has this much room left */
#define WBUF_VACUUM_SEAL_PAGES 8	/* pages from which VACUUM seals an open buffer */
/* STOR[STOR-BM25-06]: wbuf 1024B wide bloom (13.1%/pg) + 4B/term hash (33%/rec); ABI-locked, shrink via early seal */
bool
sift_wbuf_bloom_has(const uint64 *bloom, int nwords, uint32 h)
{
	uint32		a,
				b;

	bloom_probes(nwords, h, &a, &b);
	return ((bloom[a >> 6] >> (a & 63)) & (bloom[b >> 6] >> (b & 63)) & 1) != 0;
}

/* the format a buffer opened now has */
static uint16
new_format(Relation index)
{
	const SiftOptions *opts = sift_index_options(index);
	SiftAnalyzerConfig cfg;

	if (sift_test_wbuf_narrow)
		return 0;
	if (sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT) && opts->positions
#ifdef SIFT_TESTING
		&& !sift_test_no_heap_positions
#endif
		)
	{
		sift_analyzer_config_from_options(opts, &cfg);
		if (!cfg.keyword)
			return SIFT_WBUF_FORMAT_POS;
	}
	return IndexRelationGetNumberOfKeyAttributes(index) > 1 || *sift_options_fields(opts) ?
		SIFT_WBUF_FORMAT_FIELDS : SIFT_WBUF_FORMAT_WIDE;
}

static uint32
limit_pages(Relation index)
{
	if (index->rd_index->indisunique)
		return 2 * SIFT_LANES;
	return Max(2 * SIFT_LANES, (uint64) sift_index_options(index)->write_buffer_limit * 1024 / BLCKSZ);
}

static void
stamp_sealed_summary(Relation index, uint64 gen, const SiftSegEntry *entry)
{
	if (gen == 0 || !claim(index, gen, false))
		return;
	sift_wbuf_stamp_summary(index, entry);
	unclaim(index, gen);
}

uint64
sift_wbuf_seal(Relation index, bool force)
{
	uint16		format = new_format(index);
	SiftSegEntry sealed = {0};
	uint64		gen = sift_lane_seal_ex(index, force, hdr_size(format), format, 0, limit_pages(index), sift_wbuf_has_docs, &sealed);

	stamp_sealed_summary(index, gen, &sealed);
	return gen;
}

uint64
sift_wbuf_rotate(Relation index)
{
	uint16		format = new_format(index);
	SiftSegEntry sealed = {0};
	uint64		gen = sift_lane_rotate_ex(index, hdr_size(format), format, 0, &sealed);

	stamp_sealed_summary(index, gen, &sealed);
	return gen;
}

/*
 * VACUUM seals an open buffer of WBUF_VACUUM_SEAL_PAGES pages: a search reads every document of the open buffer (and the heap pages of those not yet
 * all-visible), and the buffer is several times larger than the segment it becomes, so its rows are promoted and merged instead of waiting for a seal
 * that may never come.
 */
uint64
sift_wbuf_seal_vacuum(Relation index)
{
	uint16		format = new_format(index);
	SiftSegEntry sealed = {0};
	uint64		gen = sift_lane_seal_ex(index, false, hdr_size(format), format, 0, WBUF_VACUUM_SEAL_PAGES, sift_wbuf_has_docs, &sealed);

	stamp_sealed_summary(index, gen, &sealed);
	return gen;
}

/* Cached per relation: the active segment and the lane tails last seen */
typedef struct WbufHint
{
	uint64		gen;			/* 0: unknown */
	uint16		format;			/* of that buffer */
	BlockNumber hdr;
	BlockNumber tail[SIFT_LANES];
} WbufHint;

static WbufHint *
get_hint(Relation index)
{
	if (index->rd_amcache == NULL)
		index->rd_amcache = MemoryContextAllocZero(index->rd_indexcxt, sizeof(WbufHint));
	return index->rd_amcache;
}

static void
refresh_hint(Relation index, WbufHint *h, uint32 analyzer_hash)
{
	uint16		format = new_format(index);

	sift_lane_refresh(index, analyzer_hash, "analyzer options", hdr_size(format), format, 0, sift_maint_make_room,
					  &h->gen, &h->hdr, &h->format, h->tail);
}

static bool
terms_have_pos(const SiftTermFreq *t, int nterms)
{
	for (int i = 0; i < nterms; i++)
		if (t[i].pos != NULL && t[i].poslen > 0)
			return true;
	return false;
}

static inline uint16
term_pos_len(const SiftTermFreq *t)
{
	return (t->pos != NULL && t->poslen <= WBUF_POS_LEN_MASK) ? (uint16) t->poslen : 0;
}

static bool
terms_pos_inlineable(const SiftTermFreq *t, int nterms, int nfields)
{
	const Size	max_rec = SIFT_PAGE_PAYLOAD - sizeof(SiftWbufFieldHeaderData);
	uint32		total_pos = 0;

	for (int i = 0; i < nterms; i++)
		if (t[i].pos != NULL)
		{
			if (t[i].poslen > WBUF_POS_LEN_MASK ||
				RECSIZE_POS(1, t[i].len, nfields, t[i].poslen, false) > max_rec)
				return false;
			total_pos += t[i].poslen;
		}
	/* Skip inline positions when high-TF repeated terms would bloat open wbuf pages */
	if (total_pos > (uint32) nterms * 2)
		return false;
	return terms_have_pos(t, nterms);
}

/* Largest n whose piece of terms[0..n) fits room; -1 when not even an empty piece does */
static int
fit(Size room, const SiftTermFreq *t, int nterms, int nfields, bool store_pos,
	int *termbytes, uint32 *posbytes, bool *has_empty)
{
	int			n = 0,
				tb = 0;
	uint32		pb = 0;
	bool		empty = false;

	*termbytes = 0;
	*posbytes = 0;
	*has_empty = false;
	if ((store_pos ? RECSIZE_POS(0, 0, nfields, 0, false) : RECSIZE(0, 0, nfields)) > room)
		return -1;
	while (n < nterms)
	{
		int			ntb = tb + t[n].len;
		uint16		pl = store_pos ? term_pos_len(&t[n]) : 0;
		uint32		npb = pb + pl;
		bool		nempty = empty || (store_pos && pl == 0);
		Size		need = store_pos ? RECSIZE_POS(n + 1, ntb, nfields, npb, nempty) : RECSIZE(n + 1, ntb, nfields);

		if (need > room || (store_pos && npb > WBUF_POS_LEN_MASK))
			break;
		tb = ntb;
		pb = npb;
		empty = nempty;
		n++;
	}
	*termbytes = tb;
	*posbytes = pb;
	*has_empty = empty;
	return n;
}

static void
add_fields(Page page, uint16 format, const uint16 *fdl, int nf)
{
	SiftWbufFieldHeaderData *ph = (SiftWbufFieldHeaderData *) WBUFPAGE(page);

	if (format < SIFT_WBUF_FORMAT_FIELDS || nf == 0)
		return;
	ph->nfdocs++;
	for (int f = 0; f < nf; f++)
		ph->sum_fdl[f] += fdl[f];
}

static void
edit_fields(SiftPageEdit *edit, uint16 format)
{
	if (format >= SIFT_WBUF_FORMAT_FIELDS)
		sift_page_edit_extra(edit, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufWideHeaderData),
							 sizeof(SiftWbufFieldHeaderData) - sizeof(SiftWbufWideHeaderData));
}

static void
put_piece(Page page, uint16 format, ItemPointer tid, uint32 dl, const uint16 *fdl, int nfields, bool cont,
		  const SiftTermFreq *t, int n, int termbytes, bool store_pos, uint32 posbytes, bool has_empty)
{
	SiftWbufPageHeaderData *ph = WBUFPAGE(page);
	int			nf = cont ? 0 : nfields;
	Size		used = SiftPageGetUsed(page),
				size = store_pos ? RECSIZE_POS(n, termbytes, nf, posbytes, has_empty) : RECSIZE(n, termbytes, nf);
	SiftWbufDocData *d = (SiftWbufDocData *) (SiftPageGetData(page) + used);
	uint32	   *hash = (uint32 *) ((char *) (d + 1) + FDL_BYTES(nf));
	uint8	   *tf = (uint8 *) (hash + n),
			   *len = tf + n;
	char	   *tb = (char *) (len + n);

	memset(d, 0, size);
	d->tid = *tid;
	d->flags = (cont ? SIFT_WBUF_CONT : nf ? SIFT_WBUF_FIELDDL : 0) | (store_pos ? SIFT_WBUF_POS : 0);
	d->reserved = nf;
	if (nf)
	{
		memcpy(d + 1, fdl, nf * sizeof(uint16));
		add_fields(page, format, fdl, nf);
	}
	d->nterms = n;
	d->dl = cont ? 0 : dl;
	d->termbytes = termbytes;
	for (int i = 0; i < n; i++)
	{
		hash[i] = t[i].hash;
		tf[i] = t[i].tf;
		len[i] = t[i].len;
		memcpy(tb, t[i].term, t[i].len);
		tb += t[i].len;
		bloom_add(ph->bloom, 4, t[i].hash);
	}
	if (store_pos)
	{
		uint16		hdr = (uint16) posbytes | (has_empty ? WBUF_POS_HAS_EMPTY : 0);
		uint8	   *bmap = (uint8 *) (tb + sizeof(hdr));
		uint8	   *pdata = bmap + WBUF_POS_BMAP_BYTES(n, has_empty);

		Assert(posbytes <= WBUF_POS_LEN_MASK);
		memcpy(tb, &hdr, sizeof(hdr));
		for (int i = 0; i < n; i++)
		{
			uint16		pl = term_pos_len(&t[i]);

			if (pl > 0)
			{
				if (has_empty)
					bmap[i >> 3] |= (uint8) (1U << (i & 7));
				memcpy(pdata, t[i].pos, pl);
				pdata += pl;
			}
		}
	}
	if (!cont)
	{
		ph->ndocs++;
		ph->sum_dl += dl;
	}
	SiftPageSetUsed(page, used + size);
}

typedef struct PieceArg
{
	ItemPointer tid;
	uint32		dl;
	const uint16 *fdl;
	int			nfields;
	bool		cont;
	const SiftTermFreq *t;
	int			n;
	int			termbytes;
	bool		store_pos;
	uint32		posbytes;
	bool		has_empty;
	bool		spans;			/* the doc goes on in the next page */
	uint16		format;
	bool		place;			/* the piece goes on the page being left */
	uint64		wide[SIFT_WBUF_WIDE_WORDS];	/* its wide bloom, built before the link is logged */
} PieceArg;

/* The page is full: the terms of its records, and those of the piece that goes in it, go to the wide bloom (the append of a record changes the head of the page, whose log record grows with the bytes it changes); built before the link is logged */
static void
wide_bloom(Page page, uint16 format, const SiftTermFreq *t, int n, uint64 *wide)
{
	memset(wide, 0, SIFT_WBUF_WIDE_WORDS * sizeof(uint64));
	for (Size pos = hdr_size(format); pos < SiftPageGetUsed(page);)
	{
		const SiftWbufDocData *d = (const SiftWbufDocData *) (SiftPageGetData(page) + pos);
		const uint32 *hash = REC_HASH(d);

		for (int i = 0; i < d->nterms; i++)
			bloom_add(wide, SIFT_WBUF_WIDE_WORDS, hash[i]);
		pos += rec_size_of(d);
	}
	for (int i = 0; i < n; i++)
		bloom_add(wide, SIFT_WBUF_WIDE_WORDS, t[i].hash);
}

static void
fill_piece(Page cp, Page np, void *arg)
{
	PieceArg   *a = arg;

	if (a->place)
	{
		put_piece(cp, a->format, a->tid, a->dl, a->fdl, a->nfields, a->cont, a->t, a->n, a->termbytes, a->store_pos, a->posbytes, a->has_empty);
		if (a->spans)
			WBUFPAGE(cp)->flags |= SIFT_WBUFPAGE_SPANS;
	}
	if (a->format >= SIFT_WBUF_FORMAT_WIDE)
	{
		SiftWbufWideHeaderData *ph = (SiftWbufWideHeaderData *) WBUFPAGE(cp);

		memcpy(ph->wide, a->wide, sizeof(ph->wide));
		ph->base.flags |= SIFT_WBUFPAGE_WIDE;
	}
}

/* Maintain open write-buffer document totals on WBUFHEADER while holding a lane tail lock (canonical tail -> header order). */
static void
wbuf_add_summary(Relation index, BlockNumber hdr_blk, uint64 gen, uint64 ndocs, uint64 sum_dl)
{
	Buffer		hb;
	Page		hp;

	if (ndocs == 0 && sum_dl == 0)
		return;
	hb = sift_lane_read_locked(index, hdr_blk, BUFFER_LOCK_EXCLUSIVE);
	hp = BufferGetPage(hb);
	if (sift_page_layout_ok(hp) && SiftPageGetOpaque(hp)->type == SIFT_PT_WBUFHEADER &&
		SiftPageGetOpaque(hp)->gen == gen &&
		SiftPageGetUsed(hp) >= SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData))
	{
		SiftWbufSummaryData sum;

		memcpy(&sum, SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, sizeof(sum));
		if (sum.magic == SIFT_WBUF_SUMMARY_MAGIC)
		{
			SiftXlog	state = sift_xlog_start(index);

			sum.ndocs += ndocs;
			sum.sum_dl += sum_dl;
			hp = sift_xlog_register(&state, hb, 0);
			memcpy(SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, &sum, sizeof(sum));
			sift_xlog_finish(&state);
		}
	}
	UnlockReleaseBuffer(hb);
}

/*
 * Writes the doc starting at the locked tail cur; returns whether the segment
 * reached write_buffer_limit. Leaves the final tail block in *tail.
 */
static bool
write_doc(Relation index, WbufHint *h, int lane, Buffer cur, ItemPointer tid, const SiftTermFreq *t,
		  int nterms, uint32 dl, const uint16 *fdl, int nfields, BlockNumber *tail)
{
	bool		crossed = false,
				first = true,
				store_pos = h->format >= SIFT_WBUF_FORMAT_POS && terms_pos_inlineable(t, nterms, nfields),
				whole_empty = false;
	int			i = 0,
				whole_bytes = 0;
	uint32		whole_pos = 0;

	for (int k = 0; k < nterms; k++)
	{
		whole_bytes += t[k].len;
		if (store_pos)
		{
			uint16		pl = term_pos_len(&t[k]);

			whole_pos += pl;
			whole_empty |= pl == 0;
		}
	}
	for (;;)
	{
		int			rem = nterms - i,
					tb;
		uint32		pb;
		bool		has_empty;
		int			n = fit(ROOM(BufferGetPage(cur)), t + i, rem, first ? nfields : 0, store_pos, &tb, &pb, &has_empty);
		bool		place;
		PieceArg	pa;

		if (n == rem)
		{
			SiftPageEdit ed;

			sift_page_edit_begin(&ed, cur, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufPageHeaderData));
			edit_fields(&ed, h->format);
			put_piece(ed.page, h->format, tid, dl, fdl, nfields, !first, t + i, n, tb, store_pos, pb, has_empty);
			sift_page_edit_end(index, &ed, 1);
			break;
		}
		/* STOR[STOR-BM25-05]: wbuf tail-split >=1KiB (uses SIFT_WBUF_CONT) + VACUUM seal >=8p (vs 1/4 limit) */
		place = n > 0 && (ROOM(BufferGetPage(cur)) >= WBUF_SPLIT_ROOM ||
						  !(first && (store_pos ? whole_pos <= WBUF_POS_LEN_MASK &&
									  RECSIZE_POS(nterms, whole_bytes, nfields, whole_pos, whole_empty) <=
									  SIFT_PAGE_PAYLOAD - hdr_size(h->format) :
									  RECSIZE(nterms, whole_bytes, nfields) <= SIFT_PAGE_PAYLOAD - hdr_size(h->format))));
		pa = (PieceArg) {tid, dl, fdl, nfields, !first, t + i, n, tb, store_pos, pb, has_empty, i + n < nterms, h->format, place};
		if (h->format >= SIFT_WBUF_FORMAT_WIDE)
			wide_bloom(BufferGetPage(cur), h->format, place ? t + i : NULL, place ? n : 0, pa.wide);
		cur = sift_lane_link(index, h->gen, h->hdr, lane, cur, hdr_size(h->format), limit_pages(index),
							 fill_piece, &pa, &crossed);
		if (place)
		{
			first = false;
			i += n;
		}
	}
	wbuf_add_summary(index, h->hdr, h->gen, 1, dl);
	*tail = BufferGetBlockNumber(cur);
	UnlockReleaseBuffer(cur);
	return crossed;
}

/* The tail of a lane of the active buffer, locked; h is a copy of the hint: a lock taken here (the maintenance opens the heap) reloads the entry and frees the cached one */
static Buffer
lock_open_tail(Relation index, WbufHint *h, int *lane)
{
	SiftAnalyzerConfig cfg;
	Buffer		buf;

	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		if (h->gen == 0)
		{
			sift_analyzer_config_from_index(index, &cfg);
			refresh_hint(index, h, cfg.hash);
		}
		if (BufferIsValid(buf = sift_lane_lock_tail(index, h->gen, h->tail, SIFT_LANES, lane)))
			return buf;
		h->gen = 0;
	}
}

static bool
sift_wbuf_append(Relation index, ItemPointer tid, const SiftTermFreq *terms, int nterms, uint32 dl, const uint16 *fdl, int nfields)
{
	WbufHint	hint = *get_hint(index);
	int			lane;
	BlockNumber tail;
	Buffer		buf = lock_open_tail(index, &hint, &lane);
	bool		crossed = write_doc(index, &hint, lane, buf, tid, terms, nterms, dl, fdl, nfields, &tail);

	hint.tail[lane] = tail;
	*get_hint(index) = hint;
	return crossed;
}

/*
 * The docs a statement inserts into an index are staged as the records of one page and written together, one log record for a page of docs and not one for each. The
 * stage is written when it is full, before and after every statement (a statement that reads the index, a trigger or a function among them, finds the docs in it, and so
 * does a parallel worker), and before the commit. A subtransaction that aborts drops the docs it staged: their rows are dead, and VACUUM may reuse their addresses, which it
 * would not for a doc that is in the index.
 */
#define STAGE_BYTES		(SIFT_PAGE_PAYLOAD - sizeof(SiftWbufFieldHeaderData))
#define STAGE_SLOTS		64		/* stages of as many indexes, a page each: 512 KB, allocated as needed and freed at the end of the transaction */
#define STAGE_PAGE(s)	((Page) (s)->page.data)
#define STAGE_HDR		sizeof(SiftWbufPageHeaderData)

typedef struct WbufStage
{
	Oid			relid;			/* InvalidOid: the slot is free */
	RelFileLocator locator;
	SubTransactionId subid;
	uint32		stmt_docs;		/* docs staged for this index in the current statement */
	PGAlignedBlock page;		/* a page of the narrow format with the staged records */
} WbufStage;

typedef struct StageCopy
{
	const char *recs;
	Size		bytes;
	uint32		ndocs;
	uint32		sum_dl;
	const uint64 *bloom;
} StageCopy;

typedef struct StageFill
{
	StageCopy	copy;
	uint16		format;
	uint64		wide[SIFT_WBUF_WIDE_WORDS];
} StageFill;

static WbufStage *stages[STAGE_SLOTS];
static int	nstages;
static int	speculating;		/* executors running an INSERT ... ON CONFLICT: only theirs may insert a speculative tuple */
static ExecutorRun_hook_type prev_run;
static ProcessUtility_hook_type prev_utility;

static Size
stage_bytes(const WbufStage *s)
{
	return SiftPageGetUsed(STAGE_PAGE(s)) - STAGE_HDR;
}

static const char *
stage_recs(const WbufStage *s)
{
	return SiftPageGetData(STAGE_PAGE(s)) + STAGE_HDR;
}

static void
stage_clear(WbufStage *s)
{
	sift_lane_init_page(STAGE_PAGE(s), STAGE_HDR);
}

/* The bytes of whole records that fit room, and their docs and dl */
static Size
stage_take(const WbufStage *s, Size room, StageCopy *c)
{
	Size		pos = 0;

	while (pos < stage_bytes(s))
	{
		const SiftWbufDocData *d = (const SiftWbufDocData *) (stage_recs(s) + pos);
		Size		size = rec_size_of(d);

		if (size > room - pos)
			break;
		pos += size;
		c->ndocs++;
		c->sum_dl += d->dl;
	}
	return pos;
}

static void
append_recs(Page page, uint16 format, const StageCopy *c)
{
	SiftWbufPageHeaderData *ph = WBUFPAGE(page);
	Size		used = SiftPageGetUsed(page);

	memcpy(SiftPageGetData(page) + used, c->recs, c->bytes);
	ph->ndocs += c->ndocs;
	ph->sum_dl += c->sum_dl;
	if (format >= SIFT_WBUF_FORMAT_FIELDS)
		for (Size pos = 0; pos < c->bytes;)
		{
			const SiftWbufDocData *d = (const SiftWbufDocData *) (c->recs + pos);
			int			nf = REC_NFIELDS(d);

			add_fields(page, format, (const uint16 *) (d + 1), nf);
			pos += rec_size_of(d);
		}
	for (int i = 0; i < 4; i++)
		ph->bloom[i] |= c->bloom[i];
	SiftPageSetUsed(page, used + c->bytes);
}

static void
fill_stage(Page cp, Page np, void *arg)
{
	StageFill  *f = arg;

	if (f->format >= SIFT_WBUF_FORMAT_WIDE)
	{
		memcpy(((SiftWbufWideHeaderData *) WBUFPAGE(cp))->wide, f->wide, sizeof(f->wide));
		WBUFPAGE(cp)->flags |= SIFT_WBUFPAGE_WIDE;
	}
	append_recs(np, f->format, &f->copy);
}

/* The staged docs go to the tail of a lane in one record, and those that do not fit it to a new page in another */
static void
flush_stage(Relation index, WbufStage *s)
{
	WbufHint	hint = *get_hint(index);
	SiftWbufPageHeaderData *sh = WBUFPAGE(STAGE_PAGE(s));
	StageCopy	c = {.recs = stage_recs(s),.bloom = sh->bloom};
	Size		total = stage_bytes(s);
	StageFill	f;
	SiftPageEdit ed;
	Buffer		buf;
	bool		crossed = false;
	int			lane;

	if (total == 0)
		return;
	if (sift_index_quarantined(index))
	{
		sift_quarantine_stopped(index, SIFT_SKIP_WRITE);
		stage_clear(s);
		return;
	}
	buf = lock_open_tail(index, &hint, &lane);
	c.bytes = stage_take(s, ROOM(BufferGetPage(buf)), &c);
	if (c.bytes > 0)
	{
		Size		rem = total - c.bytes;

		sift_page_edit_begin(&ed, buf, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufPageHeaderData));
		edit_fields(&ed, hint.format);
		append_recs(ed.page, hint.format, &c);
		sift_page_edit_end(index, &ed, 1);
		wbuf_add_summary(index, hint.hdr, hint.gen, c.ndocs, c.sum_dl);
		/* Drop the already WAL-logged prefix before linking so a savepoint rollback or error cannot double-flush it */
		if (rem > 0)
		{
			char	   *recs = SiftPageGetData(STAGE_PAGE(s)) + STAGE_HDR;

			memmove(recs, recs + c.bytes, rem);
			sh->ndocs -= c.ndocs;
			sh->sum_dl -= c.sum_dl;
			SiftPageSetUsed(STAGE_PAGE(s), STAGE_HDR + rem);
		}
		else
			stage_clear(s);
	}
	if (stage_bytes(s) > 0)
	{
		f = (StageFill) {{stage_recs(s), stage_bytes(s), sh->ndocs, sh->sum_dl, sh->bloom}, hint.format};
		if (hint.format >= SIFT_WBUF_FORMAT_WIDE)
			wide_bloom(BufferGetPage(buf), hint.format, NULL, 0, f.wide);
		buf = sift_lane_link(index, hint.gen, hint.hdr, lane, buf, hdr_size(hint.format), limit_pages(index), fill_stage, &f, &crossed);
		wbuf_add_summary(index, hint.hdr, hint.gen, f.copy.ndocs, f.copy.sum_dl);
		stage_clear(s);
	}
	hint.tail[lane] = BufferGetBlockNumber(buf);
	UnlockReleaseBuffer(buf);
	*get_hint(index) = hint;
	if (crossed)
		sift_maint_after_seal(index, s->stmt_docs >= SELF_PROMOTE_MIN_DOCS);
}

/* The stage of an index that is still in use is written, and its slot is free: of an index that is gone or has another file (a REINDEX or a TRUNCATE rebuilt it from the rows) it is dropped */
static void
flush_slot(WbufStage *s)
{
	Relation	index = try_relation_open(s->relid, RowExclusiveLock);

	if (index != NULL)
	{
		if (RelFileLocatorEquals(s->locator, index->rd_locator))
			flush_stage(index, s);
		relation_close(index, NoLock);
	}
	s->relid = InvalidOid;
}

/* A free slot: a new one while there are fewer than STAGE_SLOTS, else the fullest stage is written, so that every write takes as many docs as it can */
static WbufStage *
free_slot(void)
{
	WbufStage  *victim = NULL;

	for (int i = 0; i < nstages; i++)
		if (!OidIsValid(stages[i]->relid))
			return stages[i];
	if (nstages < STAGE_SLOTS)
	{
		stages[nstages] = MemoryContextAlloc(TopTransactionContext, sizeof(WbufStage));
		return stages[nstages++];
	}
	for (int i = 0; i < nstages; i++)
		if (victim == NULL || stage_bytes(stages[i]) > stage_bytes(victim))
			victim = stages[i];
	flush_slot(victim);
	return victim;
}

static void
free_stages(void)
{
	nstages = 0;
}

static WbufStage *
stage_for(Relation index)
{
	WbufStage  *s = NULL;

	sift_xact_touch();
	for (int i = 0; i < nstages && s == NULL; i++)
		if (stages[i]->relid == RelationGetRelid(index))
			s = stages[i];
	if (s == NULL)
	{
		s = free_slot();
		s->relid = RelationGetRelid(index);
		s->locator = index->rd_locator;
		s->stmt_docs = 0;
		stage_clear(s);
	}
	else if (!RelFileLocatorEquals(s->locator, index->rd_locator))
	{
		s->locator = index->rd_locator;
		s->stmt_docs = 0;
		stage_clear(s);
	}
	else if (s->subid != GetCurrentSubTransactionId())
		flush_stage(index, s);
	s->subid = GetCurrentSubTransactionId();
	return s;
}

static bool
stage_append(Relation index, ItemPointer tid, const SiftTermFreq *terms, int nterms, uint32 dl, const uint16 *fdl, int nfields, bool use_pos, uint32 stmt_docs)
{
	WbufStage  *s = stage_for(index);
	bool		store_pos = use_pos && terms_pos_inlineable(terms, nterms, nfields),
				has_empty;
	int			tb;
	uint32		pb;

	s->stmt_docs = stmt_docs;
	for (int attempt = 0; attempt < 2; attempt++)
	{
		if (fit(STAGE_BYTES - stage_bytes(s), terms, nterms, nfields, store_pos, &tb, &pb, &has_empty) == nterms)
		{
			put_piece(STAGE_PAGE(s), 0, tid, dl, fdl, nfields, false, terms, nterms, tb, store_pos, pb, has_empty);
			return false;
		}
		flush_stage(index, s);
	}
	return sift_wbuf_append(index, tid, terms, nterms, dl, fdl, nfields);
}

static void
flush_all(void)
{
	for (int i = 0; i < nstages; i++)
		if (OidIsValid(stages[i]->relid))
			flush_slot(stages[i]);
}

static bool
staged_any(void)
{
	for (int i = 0; i < nstages; i++)
		if (OidIsValid(stages[i]->relid))
			return true;
	return false;
}

static bool
on_conflict(const Plan *plan)
{
	return plan != NULL && IsA(plan, ModifyTable) && ((const ModifyTable *) plan)->onConflictAction != ONCONFLICT_NONE;
}

/* The statement inserts with ON CONFLICT, at its top or in a WITH */
static bool
speculates(const PlannedStmt *ps)
{
	if (on_conflict(ps->planTree))
		return true;
	foreach_ptr(Plan, sub, ps->subplans)
		if (on_conflict(sub))
			return true;
	return false;
}

static void
stage_run(SIFT_RUN_PARAMS)
{
	bool		spec = speculates(qd->plannedstmt);

	flush_all();
	speculating += spec;
	PG_TRY();
	{
		if (prev_run != NULL)
			prev_run(SIFT_RUN_ARGS);
		else
			standard_ExecutorRun(SIFT_RUN_ARGS);
	}
	PG_FINALLY();
	{
		speculating -= spec;
	}
	PG_END_TRY();
	flush_all();
}

static void
stage_utility(PlannedStmt *pstmt, const char *query, bool readonly, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest,
			  QueryCompletion *qc)
{
	flush_all();
	if (prev_utility != NULL)
		prev_utility(pstmt, query, readonly, context, params, env, dest, qc);
	else
		standard_ProcessUtility(pstmt, query, readonly, context, params, env, dest, qc);
	flush_all();
}

static void
stage_xact(XactEvent event, void *arg)
{
	if ((event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE) && staged_any())
	{
		PushActiveSnapshot(GetTransactionSnapshot());
		flush_all();
		PopActiveSnapshot();
	}
	else if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT)
		free_stages();
}

static void
stage_subxact(SubXactEvent event, SubTransactionId mine, SubTransactionId parent, void *arg)
{
	for (int i = 0; i < nstages; i++)
		if (OidIsValid(stages[i]->relid) && stages[i]->subid == mine)
		{
			if (event == SUBXACT_EVENT_ABORT_SUB)
				stages[i]->relid = InvalidOid;
			else if (event == SUBXACT_EVENT_COMMIT_SUB)
				stages[i]->subid = parent;
		}
}

void
sift_wbuf_stage_init(void)
{
	prev_run = ExecutorRun_hook;
	ExecutorRun_hook = stage_run;
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = stage_utility;
	sift_xact_callback(stage_xact, NULL);
	sift_subxact_callback(stage_subxact, NULL);
}

/*
 * A doc of a speculative insertion (ON CONFLICT) that loses is dead at once and VACUUM may reuse its address before the statement ends, so its doc is written and not staged;
 * of a table that is not a heap there is no telling under ON CONFLICT. A non-unique index is told UNIQUE_CHECK_NO under ON CONFLICT too, so the heap tuple is read only while
 * such a statement runs.
 */
static bool
stageable(Relation heap, ItemPointer tid)
{
	Buffer		buf;
	Page		page;
	bool		ok;

	if (speculating == 0)
		return true;
	if (heap->rd_rel->relam != HEAP_TABLE_AM_OID)
		return false;
	buf = ReadBuffer(heap, ItemPointerGetBlockNumber(tid));
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	ok = !HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(page, PageGetItemId(page, ItemPointerGetOffsetNumber(tid))));
	UnlockReleaseBuffer(buf);
	return ok;
}

static char out_of_service;		/* the cache of an index that is out of service for the rest of the statement: its address only */

typedef struct SiftInsertState
{
	SiftAnalyzer *analyzer;
	SiftUniqueProbe *prober;
	SiftDocKeys keys;
	uint32		layout;
	uint32		stmt_docs;
	bool		pos_eligible;
} SiftInsertState;

static inline bool
insert_use_pos(const SiftInsertState *st)
{
	return st->pos_eligible && !sift_test_wbuf_narrow
#ifdef SIFT_TESTING
		&& !sift_test_no_heap_positions
#endif
		;
}

bool
sift_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap,
			  IndexUniqueCheck checkUnique, bool indexUnchanged, IndexInfo *indexInfo)
{
	SiftInsertState *st;
	SiftAnalyzer *an;
	SiftTermFreq *terms;
	uint32		dl;
	uint16		fdl[SIFT_MAX_FIELDS];
	int			n;
	uint64		key;
	bool		keyed,
				unique = true,
				crossed,
				use_pos;
	text	   *t;
	if (indexInfo->ii_AmCache == &out_of_service || sift_index_quarantined(index))
	{
		if (!index->rd_index->indisunique &&
			sift_bm25_assemble_doc(index, values, isnull, CurrentMemoryContext) == NULL)
			return true;
		indexInfo->ii_AmCache = &out_of_service;
		sift_quarantine_stopped(index, SIFT_SKIP_WRITE);
		return false;
	}
	if ((st = indexInfo->ii_AmCache) == NULL)
	{
		const SiftOptions *opts = sift_index_options(index);
		SiftAnalyzerConfig cfg;

		sift_analyzer_config_from_index(index, &cfg);
		st = indexInfo->ii_AmCache = MemoryContextAllocZero(indexInfo->ii_Context, sizeof(*st));
		st->layout = cfg.hash;
		/* Synthetic prefix terms are expanded at segment promotion; wbuf scans match prefixes on base tokens. */
		cfg.prefix_len = 0;
		st->analyzer = sift_analyzer_create(&cfg, indexInfo->ii_Context);
		st->pos_eligible = opts->positions && !cfg.keyword &&
			sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT);
		sift_bm25_doc_keys(index, &st->keys, indexInfo->ii_Context);
	}
	t = sift_bm25_keys_doc(&st->keys, values, isnull, CurrentMemoryContext);
	if (t == NULL)
		return true;
	an = st->analyzer;
	use_pos = insert_use_pos(st);
	sift_analyzer_set_positions(an, use_pos);
	keyed = index->rd_index->indisunique && sift_bm25_keys_unique(&st->keys, values, isnull, &key);
	if (keyed && checkUnique != UNIQUE_CHECK_NO && st->prober == NULL)
		st->prober = sift_bm25_unique_probe(heap, index, indexInfo->ii_Context);
	if (keyed && checkUnique == UNIQUE_CHECK_EXISTING)
		return sift_bm25_unique_check(st->prober, values, isnull, heap_tid, checkUnique, key, st->layout);
	n = sift_analyze_doc(an, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), &terms, &dl);
	if (keyed)
		n = sift_bm25_unique_terms(an, terms, n, key, &dl, &terms);
	sift_field_dl(terms, n, sift_analyzer_nfields(an), fdl);
	if (keyed && checkUnique != UNIQUE_CHECK_NO)
		unique = sift_bm25_unique_check(st->prober, values, isnull, heap_tid, checkUnique, key, st->layout);
	st->stmt_docs++;
	crossed = (keyed || !stageable(heap, heap_tid)) ?
		sift_wbuf_append(index, heap_tid, terms, n, dl, fdl, sift_analyzer_nfields(an)) :
		stage_append(index, heap_tid, terms, n, dl, fdl, sift_analyzer_nfields(an), use_pos, st->stmt_docs);
	sift_analyzer_reset(an);
	if (keyed && checkUnique != UNIQUE_CHECK_NO)
		sift_bm25_unique_release(index, key);
	if (crossed)
		sift_maint_after_seal(index, st->stmt_docs >= SELF_PROMOTE_MIN_DOCS);
	return unique;
}
