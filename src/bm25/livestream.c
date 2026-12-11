/*
 * bm25/livestream.c - the live part of a segment streamed: the input of a merge (sift_seg_stream) and the collecting dump.
 */
#include "core/host.h"

#include "bm25/kernels/kernels.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"
#include "core/memtrack.h"

static void
lru_unlink(DocLru *lru, SBDocs *e)
{
	*(e->newer ? &e->newer->older : &lru->newest) = e->older;
	*(e->older ? &e->older->newer : &lru->oldest) = e->newer;
}

static void
lru_push(DocLru *lru, SBDocs *e)
{
	e->newer = NULL;
	e->older = lru->newest;
	*(lru->newest ? &lru->newest->newer : &lru->oldest) = e;
	lru->newest = e;
}

/* What the cache is charged with, add more bytes of entries */
static Size
lru_charge(const DocLru *lru, Size add)
{
	Size		held = lru->used + add;

	if (lru->held[0])
		held += MemoryContextMemAllocated(lru->held[0], true) + MemoryContextMemAllocated(lru->held[1], true) -
			MemoryContextMemAllocated(lru->entries, true);
	return held;
}

/*
 * The dirty bit of an SB is cached when the segment is first asked for docs, and goes stale when docs are deleted through the
 * same SiftSegment later (the MariaDB merge drops its dead documents first): a segment with a vacuumed doc is dirty in every SB
 */
static void
dirty_everywhere(const SiftSegment *seg, SiftDocChunk *ch)
{
	ch->dirty = (seg->entry.flags & SIFT_SEG_DIRTY) != 0;
}

/* Where the row of each page of the SB starts (a row ends past the last doc of its page) and the slots of all of them, in e->start */
static void
sbdocs_layout(SiftSegment *seg, const SiftDocChunk *ch, SBDocs *e)
{
	e->start[0] = 0;
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		uint64		present[SIFT_OFFMASK_WORDS];
		int			len = 0;

		if (ch->pagemask[p / 64] & (1ULL << (p % 64)))
		{
			sift_seg_page(seg, ch, p, present, NULL);
			for (int wd = SIFT_OFFMASK_WORDS - 1; wd >= 0 && len == 0; wd--)
				if (present[wd])
					len = wd * 64 + 64 - __builtin_clzll(present[wd]);
		}
		e->start[p + 1] = e->start[p] + len;
	}
}

static inline uint16
sbdocs_slot_dl(const SBDocs *e, uint32 slot)
{
	if (e->bits == 16)
		return ((const uint16 *) e->dl)[slot];
	return e->bits == 8 ? e->dl[slot] : e->dl[slot / 2] >> (slot % 2 * 4) & 15;
}

static inline void
sbdocs_put_dl(SBDocs *e, uint32 slot, uint16 dl)
{
	if (e->bits == 16)
		((uint16 *) e->dl)[slot] = dl;
	else if (e->bits == 8)
		e->dl[slot] = dl;
	else
		e->dl[slot / 2] |= dl << (slot % 2 * 4);
}

/* The bits a slot of the SB needs for the longest of its docs */
static uint8
sbdocs_bits(SiftSegment *seg, const SiftDocChunk *ch, const SBDocs *e)
{
	uint16		maxdl = 0;

	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		const uint16 *dl;

		if (e->start[p + 1] == e->start[p])
			continue;
		sift_seg_page(seg, ch, p, NULL, &dl);
		for (uint32 i = 0; i < e->start[p + 1] - e->start[p]; i++)
			maxdl = Max(maxdl, dl[i]);
	}
	return maxdl < 16 ? 4 : maxdl < 256 ? 8 : 16;
}

/* The vacuumed docs of page p in e->dead */
static bool
sbdocs_mark_dead(SiftSegment *seg, const SiftDocChunk *ch, int p, const uint64 *present, SBDocs *e)
{
	uint64		live[SIFT_OFFMASK_WORDS];
	bool		any = false;

	sift_seg_page_live(seg, ch, p, live);
	for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
		for (uint64 m = present[wd] & ~live[wd]; m; m &= m - 1, any = true)
		{
			uint32		slot = e->start[p] + wd * 64 + __builtin_ctzll(m);

			e->dead[slot / 8] |= 1 << (slot % 8);
		}
	return any;
}

/* The docs of the SB at position at of the directory: the entry, the dl of its rows at the width they need and their vacuumed bits in one allocation, whose size the cache counts */
static SBDocs *
sbdocs_build(DocCache *dc, int64 at)
{
	SiftSegment *seg = dc->seg;
	SiftDocChunk ch;
	SBDocs		layout;
	uint32		total;
	Size		dllen,
				deadlen;
	SBDocs	   *e;
	bool		anydead = false;

	sift_seg_docs(seg, docmap(seg)->dir[at].sb, &ch);
	dirty_everywhere(seg, &ch);
	sbdocs_layout(seg, &ch, &layout);
	layout.bits = sbdocs_bits(seg, &ch, &layout);
	total = layout.start[SIFT_SB_PAGES];
	dllen = ((Size) total * layout.bits + 7) / 8;
	deadlen = ch.dirty ? (total + 7) / 8 : 0;
	/* check-memory: allow the docs of one superblock (at most 256 pages of 291 rows) */
	e = MemoryContextAllocZero(dc->mcxt, sizeof(SBDocs) + dllen + deadlen);
	e->size = sizeof(SBDocs) + dllen + deadlen;
	e->dc = dc;
	memcpy(e->start, layout.start, sizeof(layout.start));
	e->bits = layout.bits;
	e->dl = (uint8 *) (e + 1);
	e->dead = e->dl + dllen;
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		uint64		present[SIFT_OFFMASK_WORDS];
		const uint16 *dl;

		if (e->start[p + 1] == e->start[p])
			continue;
		sift_seg_page(seg, &ch, p, present, &dl);
		for (uint32 i = 0; i < e->start[p + 1] - e->start[p]; i++)
			sbdocs_put_dl(e, e->start[p] + i, dl[i]);
		if (ch.dirty)
			anydead |= sbdocs_mark_dead(seg, &ch, p, present, e);
	}
	if (!anydead)
		e->dead = NULL;
	e->at = at;
	return e;
}

SBDocs *
sbdocs_get(DocCache *dc, uint32 sb)
{
	DocMap	   *dm = docmap(dc->seg);
	DocLru	   *lru = dc->lru;
	int64		at = sb_search(dm, sb);
	SBDocs	   *e;

	if (at == dm->nsb || dm->dir[at].sb != sb)
		corrupt(dc->seg, "A posting lies in SB %u, which has no docs.", sb);
	if ((e = dc->sb[at]) != NULL)
	{
		if (e != lru->newest)
		{
			lru_unlink(lru, e);
			lru_push(lru, e);
		}
		return e;
	}
	e = sbdocs_build(dc, at);
	while (lru->oldest && lru_charge(lru, e->size) > lru->budget)
	{
		SBDocs	   *old = lru->oldest;

		lru_unlink(lru, old);
		old->dc->sb[old->at] = NULL;
		lru->used -= old->size;
		pfree(old);
	}
	dc->sb[at] = e;
	lru->used += e->size;
	lru_push(lru, e);
	/* the inputs of a merge give back the SB they decoded once its entry is built: a hit needs none of it */
	if (lru != &dc->own)
		sift_seg_release_sb(dc->seg);
	return e;
}

/* The dl of the doc with this key, vacuumed or not; a posting of a doc the SB does not have is corruption */
uint16
sbdocs_raw(DocCache *dc, const SBDocs *e, SiftKey key, uint32 *slot)
{
	int			page = sift_key_block(key) & (SIFT_SB_PAGES - 1),
				off = (key & 0xFFFF) - 1;

	if (off < 0 || (uint32) off >= e->start[page + 1] - e->start[page] || sbdocs_slot_dl(e, *slot = e->start[page] + off) == 0)
		corrupt(dc->seg, "Posting (%u,%u) is not a doc of the segment.", sift_key_block(key), (uint32) (key & 0xFFFF));
	return sbdocs_slot_dl(e, *slot);
}

/* The dl of the doc with this key, 0 when it was vacuumed */
static uint16
sbdocs_dl(DocCache *dc, const SBDocs *e, SiftKey key)
{
	uint32		slot;
	uint16		dl = sbdocs_raw(dc, e, key, &slot);

	return e->dead && (e->dead[slot / 8] >> (slot % 8) & 1) ? 0 : dl;
}

void
doccache_init(DocCache *dc, SiftSegment *seg, MemoryContext mcxt, Size budget)
{
	*dc = (DocCache) {.seg = seg,.mcxt = mcxt,.own = {.budget = budget}};
	dc->lru = &dc->own;
	if (budget == 0)
		return;
	dc->sb = MemoryContextAlloc(mcxt, docmap(seg)->nsb * sizeof(SBDocs *));
	memset(dc->sb, 0, docmap(seg)->nsb * sizeof(SBDocs *));
}

/* A term can have this many postings (a group, the most the evaluator decodes at once) */
#define STREAM_POSTINGS		SIFT_GRP_MAXTIDS
/* The position records the pending postings of a term whose df went first may hold before they go */
#define STREAM_POS_KEEP		(128 * 1024)

/*
 * What reading the postings of one term takes: its decode state (tcxt, reset at every term) and the arrays of its group and pending
 * postings. A merge's cursors share a pool of them (SiftSegReaders): a cursor holds one only while it reads a term's postings.
 */
typedef struct StreamWork
{
	MemoryContext cxt;
	MemoryContext tcxt;
	struct StreamWork *next;	/* in the pool's free list */
	sift_tid   *tids;
	uint8	   *gtf;
	uint32		pcap;			/* entries of keys, tf, dl and plen */
	uint32		tcap;			/* entries of tids: a slice of a group */
	uint32		gcap;			/* entries of gtf: a group */
	SiftKey    *keys;
	uint8	   *tf;
	uint16	   *dl;
	uint32	   *plen;
	uint8	   *pos;			/* the records of the pending postings, back to back (positions only) */
	Size		poscap;
} StreamWork;

struct SiftSegReaders
{
	MemoryContext cxt;
	DocLru		lru;			/* the doc caches of the cursors */
	StreamWork *free;
	int			made;
	int			want;			/* the works it makes before it takes one from a parked cursor (sift_seg_reading_bytes) */
	struct SiftSegCursor *parked;	/* the cursors that hold a work on a term they have not begun to deliver, oldest first */
};

typedef struct Stream
{
	SiftSegment *seg;
	const SiftSegSink *sink;
	void	   *arg;
	DocCache	dc;
	StreamWork *w;
	bool		dirty;			/* some doc was vacuumed */
	bool		streaming;		/* the df of the term went first: its postings go as they come */
	int			field;
	int			nf;				/* fields whose lengths the docs deliver */
	uint16	   *legacy;			/* their lengths for a segment that has none */
	/* the live postings not yet delivered */
	uint32		n;
	Size		poslen;
} Stream;

SiftSegReaders *
sift_seg_readers(Size budget, MemoryContext inputs)
{
	SiftSegReaders *pool = palloc0(sizeof(SiftSegReaders));

	pool->cxt = CurrentMemoryContext;
	pool->want = SIFT_SEG_READING_AT_ONCE;
	pool->lru = (DocLru) {.budget = budget,.held = {inputs, CurrentMemoryContext},
	.entries = AllocSetContextCreate(CurrentMemoryContext, "sift doc cache", ALLOCSET_SMALL_SIZES)};
	return pool;
}

static StreamWork *
work_new(MemoryContext mcxt)
{
	MemoryContext cxt = AllocSetContextCreate(mcxt, "sift stream work", ALLOCSET_SMALL_SIZES);
	StreamWork *w = MemoryContextAllocZero(cxt, sizeof(StreamWork));

	w->cxt = cxt;
	w->tcxt = sift_mem_allocset_create(cxt, "sift stream term");
	return w;
}

static void
work_give(SiftSegReaders *pool, StreamWork *w)
{
	MemoryContextReset(w->tcxt);
	w->next = pool->free;
	pool->free = w;
}

/* The tf of a group of k postings (what decodes at once), growing from 256 to what the groups of the segment need */
static void
stream_reserve_tf(Stream *s, uint32 k)
{
	if (k <= s->w->gcap)
		return;
	s->w->gcap = Min(Max(k, Max(256, 2 * s->w->gcap)), STREAM_POSTINGS);
	SIFT_REGROW_IN(s->w->cxt, s->w->gtf, s->w->gcap + SIFT_KERN_PAD);
}

/* The pages of a group read at once: what the arrays of a stream hold does not grow with the docs an SB of the segment has */
#define STREAM_SLICE_PAGES	32
#define STREAM_SLICES		(SIFT_SB_PAGES / STREAM_SLICE_PAGES)

/* The keys of the postings of the pages of slice w of the group in s->w->tids, and their number */
static uint32
stream_slice(Stream *s, const sift_grp *g, int w)
{
	uint64		mask[SIFT_PAGEMASK_WORDS] = {0};
	int			word = w * STREAM_SLICE_PAGES / 64;
	uint32		k;

	if ((mask[word] = g->pages[word] & (((1ULL << STREAM_SLICE_PAGES) - 1) << (w * STREAM_SLICE_PAGES % 64))) == 0)
		return 0;
	if ((k = sift_grp_count_mask(g, mask)) > s->w->tcap)
	{
		s->w->tcap = Min(Max(k, Max(256, 2 * s->w->tcap)), STREAM_POSTINGS);
		SIFT_REGROW_IN(s->w->cxt, s->w->tids, (Size) s->w->tcap * sizeof(sift_tid));
	}
	return sift_grp_tids(g, mask, s->w->tids);
}

/* The pending postings: k more */
static void
stream_reserve_pending(Stream *s, uint32 k)
{
	StreamWork *w = s->w;

	if (s->n + k <= w->pcap)
		return;
	w->pcap = Min(Max(s->n + k, Max(256, 2 * w->pcap)), STREAM_POSTINGS);
	SIFT_REGROW_IN(w->cxt, w->keys, (Size) w->pcap * sizeof(SiftKey));
	SIFT_REGROW_IN(w->cxt, w->tf, w->pcap);
	SIFT_REGROW_IN(w->cxt, w->dl, (Size) w->pcap * sizeof(uint16));
	SIFT_REGROW_IN(w->cxt, w->plen, (Size) w->pcap * sizeof(uint32));
}

static void
stream_flush(Stream *s, bool haspos)
{
	if (s->n > 0)
		s->sink->postings(s->arg, s->w->keys, s->w->tf, s->w->dl, haspos ? s->w->pos : NULL, haspos ? s->w->plen : NULL, s->n);
	s->n = 0;
	s->poslen = 0;
}

/* The tf of the postings of the group, which its slices take in turn */
static void
stream_group_tf(Stream *s, SiftPostingCursor *c, const sift_grp *g)
{
	stream_reserve_tf(s, sift_grp_count(g));
	sift_post_group_tf(c, s->w->gtf);
}

/* Adds the live postings of slice w of the group to the pending ones, rank: of its first posting in the group; pr: the records of the term (read in step with the postings) */
static uint32
stream_slice_add(Stream *s, const sift_grp *g, const SBDocs *e, int w, uint32 rank, SiftPosReader *pr)
{
	uint32		k = stream_slice(s, g, w);
	StreamWork *sw = s->w;
	SiftDocChunk dc;
	const uint16 *fdl = NULL;
	int			field_page = -1;

	if (k && s->field >= 0)
		sift_seg_docs(s->seg, g->gid, &dc);

	stream_reserve_pending(s, k);
	for (uint32 j = 0; j < k; j++)
	{
		uint16		dl = sbdocs_dl(&s->dc, e, sw->tids[j]);
		uint32		len = 0;
		const uint8 *rec = pr ? sift_post_pos_next(pr, &len) : NULL;

		if (dl == 0)
			continue;
		if (rec)
		{
			if (s->poslen + len > sw->poscap)
			{
				sw->poscap = Max(s->poslen + len, Max(1024, sw->poscap * 2));
				SIFT_REGROW_HUGE_IN(sw->cxt, sw->pos, sw->poscap);
			}
			memcpy(sw->pos + s->poslen, rec, len);
			s->poslen += len;
			sw->plen[s->n] = len;
		}
		sw->keys[s->n] = sw->tids[j];
		sw->tf[s->n] = sw->gtf[rank + j];
		if (s->field >= 0)
		{
			int			page = sift_key_block(sw->tids[j]) & (SIFT_SB_PAGES - 1),
						off = (sw->tids[j] & 0xFFFF) - 1;

			if (s->legacy)
				dl = sift_seg_doc_field_dl(s->seg, &dc, page, off, s->legacy, s->nf, s->field);
			else
			{
				if (page != field_page)
				{
					const uint16 *rows[SIFT_BLK_PAGES];
					int			pg = page % SIFT_BLK_PAGES;

					sift_seg_block_field_dl(s->seg, &dc, page / SIFT_BLK_PAGES, 1U << pg, s->field, rows);
					fdl = rows[pg];
					field_page = page;
				}
				dl = fdl[off];
			}
		}
		sw->dl[s->n++] = dl;
		if (s->streaming && s->poslen >= STREAM_POS_KEEP)
			stream_flush(s, true);
	}
	return k;
}

/* Live postings of the term, counted without delivering them */
static uint64
stream_count(Stream *s, SiftPostingCursor *c)
{
	uint64		live = 0;

	for (const sift_grp *g = sift_next(sift_post_cursor(c)); g; g = sift_next(sift_post_cursor(c)))
	{
		live += sift_seg_sb_dirty(s->seg, g->gid) ?
			sift_seg_live_count(s->seg, g, g->pages) : sift_grp_count(g);
	}
	sift_post_rewind(c);
	return live;
}

static bool
stream_term(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	Stream	   *s = arg;
	SiftPostingCursor *c = sift_post_open_stream(&s->seg->sr, info, s->w->tcxt);
	bool		haspos = (info->flags & SIFT_TERM_POS) != 0,
				buffered = s->dirty && info->df <= STREAM_POSTINGS;
	SiftPosReader *pr = haspos ? sift_post_pos_reader(c, s->w->tcxt) : NULL;
	SiftTermInfo live = *info;

	s->field = s->sink->field_posting_dl && SIFT_FIELD_TERM(term[0], s->nf) ? (unsigned char) term[0] - SIFT_FIELD_BASE : -1;
	/* the df of a term goes first: known, counted, or (a small term of a vacuumed segment) that of its buffered postings */
	if (s->dirty && !buffered)
		live.df = stream_count(s, c);
	if (!buffered && live.df > 0)
		s->sink->term(s->arg, term, len, &live);
	s->streaming = !buffered;
	if (buffered || live.df > 0)
		for (const sift_grp *g = sift_next(sift_post_cursor(c)); g; g = sift_next(sift_post_cursor(c)))
		{
			const SBDocs *docs = sbdocs_get(&s->dc, g->gid);

			stream_group_tf(s, c, g);
			for (int w = 0, rank = 0; w < STREAM_SLICES; w++)
			{
				rank += stream_slice_add(s, g, docs, w, rank, pr);
				if (!buffered)
					stream_flush(s, haspos);
			}
		}
	if (buffered && s->n > 0)
	{
		live.df = s->n;
		s->sink->term(s->arg, term, len, &live);
		stream_flush(s, haspos);
	}
	MemoryContextReset(s->w->tcxt);
	CHECK_FOR_INTERRUPTS();
	return true;
}

/* The live docs of the segment in key order, a batch at a time */
static void
stream_docs(Stream *s)
{
	SiftSegment *seg = s->seg;
	SiftDocChunk ch;
	SiftKey		keys[1024];
	uint16		dl[1024];
	uint16	   *fdl = s->nf ? palloc(lengthof(keys) * s->nf * sizeof(uint16)) : NULL;
	int			n = 0;

	for (uint32 sb = seg->hdr->sb_lo; sb <= seg->hdr->sb_hi && sift_seg_docs_next(seg, sb, &ch); sb = ch.sb + 1)
	{
		dirty_everywhere(seg, &ch);
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			uint64		live[SIFT_OFFMASK_WORDS];
			const uint16 *row;

			if (!(ch.pagemask[p / 64] & (1ULL << (p % 64))))
				continue;
			sift_seg_page(seg, &ch, p, live, &row);
			if (ch.dirty)
				sift_seg_page_live(seg, &ch, p, live);
			for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
				for (uint64 m = live[wd]; m; m &= m - 1)
				{
					int			o = wd * 64 + __builtin_ctzll(m);

					keys[n] = ((SiftKey) (ch.sb * SIFT_SB_PAGES + p) << 16) | (o + 1);
					if (s->nf)
							sift_seg_doc_fields(seg, &ch, p, o, s->legacy, s->nf, fdl + n * s->nf);
						dl[n++] = row[o];
					if (n == lengthof(keys))
					{
						s->sink->docs(s->arg, keys, dl, fdl, n);
						n = 0;
					}
				}
		}
		CHECK_FOR_INTERRUPTS();
	}
	if (n > 0)
		s->sink->docs(s->arg, keys, dl, fdl, n);
}

void
sift_seg_stream(SiftSegment *seg, Size budget, const SiftSegSink *sink, void *arg)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift stream");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	Stream		s = {.seg = seg,.sink = sink,.arg = arg,.dirty = (seg->entry.flags & SIFT_SEG_DIRTY) != 0};

	doccache_init(&s.dc, seg, cxt, budget);
	s.nf = sift_seg_index_nfields(seg);
	if (s.nf && seg->fmt < SIFT_SEGFMT_FIELDDL)
		s.legacy = sift_seg_legacy_field_dl(seg, s.nf, cxt);
	s.w = work_new(cxt);
	stream_docs(&s);
	if (sink->term)
		sift_dict_scan(seg->dict, NULL, 0, NULL, 0, stream_term, &s);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
}

struct SiftSegCursor
{
	Stream		s;
	MemoryContext cxt;
	SiftSegReaders *pool;			/* where the work of a term comes from (s.w while the cursor holds one) */
	struct SiftSegCursor *next_parked;	/* in pool->parked */
	bool		parked;
	/* docs */
	uint32		next_sb;
	bool		docs_started;
	SiftDocChunk ch;
	int			page;
	int			wd;
	uint64		live[SIFT_OFFMASK_WORDS];
	const uint16 *row;
	uint64		m;
	uint16		fdl[SIFT_MAX_FIELDS];	/* the lengths of the fields of the doc last returned */
	/* terms */
	SiftDictIter *dit;
	SiftTermInfo found;			/* the term the cursor is on */
	SiftPostingCursor *pc;
	SiftPosReader *pr;
	const sift_grp *g;			/* the group being read, its next slice and the rank of that slice's first posting */
	int			w;
	uint32		rank;
	uint32		ri;				/* of the pending postings, the next to deliver */
	Size		poff;			/* ... and where its record starts in s.pos */
};

SiftSegCursor *
sift_seg_cursor(SiftSegment *seg, SiftSegReaders *pool, const char *lo, int lolen)
{
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift cursor", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSegCursor *c = palloc0(sizeof(SiftSegCursor));
	Stream	   *s = &c->s;

	c->cxt = cxt;
	c->pool = pool;
	s->seg = seg;
	s->dirty = (seg->entry.flags & SIFT_SEG_DIRTY) != 0;
	s->nf = sift_seg_index_nfields(seg);
	doccache_init(&s->dc, seg, pool ? pool->lru.entries : cxt, pool ? pool->lru.budget : 0);
	if (pool)
		s->dc.lru = &pool->lru;
	c->page = SIFT_SB_PAGES;
	c->wd = SIFT_OFFMASK_WORDS;
	c->next_sb = seg->hdr->sb_lo;
	if (pool)
		c->dit = sift_dict_iter(seg->dict, lo, lolen, cxt);
	MemoryContextSwitchTo(old);
	return c;
}

static void
park(SiftSegCursor *c)
{
	SiftSegCursor **at = &c->pool->parked;

	while (*at)
		at = &(*at)->next_parked;
	*at = c;
	c->next_parked = NULL;
	c->parked = true;
}

static void
unpark(SiftSegCursor *c)
{
	SiftSegCursor **at = &c->pool->parked;

	while (*at != c)
		at = &(*at)->next_parked;
	*at = c->next_parked;
	c->parked = false;
}

static void term_close(SiftSegCursor *c);

/* A work for the term of a cursor: a free one, a new one while the pool has made fewer than it wants, else the oldest parked cursor's */
static StreamWork *
work_take(SiftSegReaders *pool)
{
	StreamWork *w = pool->free;
	SiftSegCursor *victim = pool->parked;

	if (w)
		pool->free = w->next;
	else if (pool->made >= pool->want && victim)
	{
		unpark(victim);
		term_close(victim);
		w = pool->free;
		pool->free = w->next;
	}
	else
	{
		w = work_new(pool->cxt);
		pool->made++;
	}
	return w;
}

/* The cursor reads the postings of its term from the first: a work from the pool, the term opened in it */
static void
term_open(SiftSegCursor *c)
{
	Stream	   *s = &c->s;

	if (s->w == NULL)
		s->w = work_take(c->pool);
	MemoryContextReset(s->w->tcxt);
	c->pc = sift_post_open_stream(&s->seg->sr, &c->found, s->w->tcxt);
	c->pr = (c->found.flags & SIFT_TERM_POS) ? sift_post_pos_reader(c->pc, s->w->tcxt) : NULL;
	s->n = c->ri = 0;
	s->poslen = c->poff = 0;
	c->g = NULL;
}

/* ... and gives the work and the SB its segment read back: the term is read, or the cursor only looked for its next live one */
static void
term_close(SiftSegCursor *c)
{
	if (c->s.w)
		work_give(c->pool, c->s.w);
	sift_seg_release_sb(c->s.seg);
	c->s.w = NULL;
	c->pc = NULL;
	c->pr = NULL;
}

void
sift_seg_cursor_close(SiftSegCursor *c)
{
	if (c->parked)
		unpark(c);
	term_close(c);
	MemoryContextDelete(c->cxt);
}

int
sift_seg_cursor_nfields(const SiftSegCursor *c)
{
	return c->s.nf;
}

bool
sift_seg_cursor_doc(SiftSegCursor *c, SiftKey *key, uint16 *dl, const uint16 **fdl)
{
	SiftSegment *seg = c->s.seg;

	if (c->s.nf && c->s.legacy == NULL && seg->fmt < SIFT_SEGFMT_FIELDDL)
		c->s.legacy = sift_seg_legacy_field_dl(seg, c->s.nf, c->cxt);

	while (c->m == 0)
	{
		if (++c->wd < SIFT_OFFMASK_WORDS)
		{
			c->m = c->live[c->wd];
			continue;
		}
		for (c->page++; c->page < SIFT_SB_PAGES; c->page++)
			if (c->ch.pagemask[c->page / 64] & (1ULL << (c->page % 64)))
				break;
		if (c->page < SIFT_SB_PAGES)
		{
			sift_seg_page(seg, &c->ch, c->page, c->live, &c->row);
			if (c->ch.dirty)
				sift_seg_page_live(seg, &c->ch, c->page, c->live);
			c->wd = 0;
			c->m = c->live[0];
			continue;
		}
		if (c->docs_started)
			c->next_sb = c->ch.sb + 1;
		if (c->next_sb > seg->hdr->sb_hi || !sift_seg_docs_next(seg, c->next_sb, &c->ch))
		{
			sift_seg_release_sb(seg);
			return false;
		}
		c->docs_started = true;
		dirty_everywhere(seg, &c->ch);
		c->page = -1;
		c->wd = SIFT_OFFMASK_WORDS;
		CHECK_FOR_INTERRUPTS();
	}
	{
		int			o = c->wd * 64 + __builtin_ctzll(c->m);

		c->m &= c->m - 1;
		*key = ((SiftKey) (c->ch.sb * SIFT_SB_PAGES + c->page) << 16) | (o + 1);
		*dl = c->row[o];
		if (c->s.nf)
			sift_seg_doc_fields(seg, &c->ch, c->page, o, c->s.legacy, c->s.nf, c->fdl);
		*fdl = c->s.nf ? c->fdl : NULL;
	}
	return true;
}

static bool
cursor_fill(SiftSegCursor *c)
{
	Stream	   *s = &c->s;

	while (c->ri == s->n)
	{
		s->n = c->ri = 0;
		s->poslen = c->poff = 0;
		if (c->g == NULL || c->w == STREAM_SLICES)
		{
			CHECK_FOR_INTERRUPTS();
			if ((c->g = sift_next(sift_post_cursor(c->pc))) == NULL)
				return false;
			stream_group_tf(s, c->pc, c->g);
			c->w = 0;
			c->rank = 0;
		}
		/* the entry of the SB, looked up again at every slice: the other inputs of a merge evict from the same cache between them */
		c->rank += stream_slice_add(s, c->g, sbdocs_get(&s->dc, c->g->gid), c->w++, c->rank, c->pr);
	}
	return true;
}

/*
 * The next term with a live posting, its first postings read to know it. The cursor keeps the work that holds them, parked: a merge keeps
 * every input on its next term but reads few at a time, so that a cursor that needs a work while the pool has what it wants takes the
 * oldest parked one's (which opens its term again when it is read, sift_seg_cursor_posting)
 */
bool
sift_seg_cursor_term(SiftSegCursor *c, const char **term, int *len, SiftTermInfo *info)
{
	Stream	   *s = &c->s;
	bool		live = false;

	if (c->parked)
		unpark(c);
	else
		SIFT_INVARIANT(s->w == NULL, "sift: a merge input left its term with postings unread, holding what reading it takes");
	while (!live && sift_dict_iter_next(c->dit, term, len, &c->found))
	{
		s->field = SIFT_FIELD_TERM((*term)[0], s->nf) ? (unsigned char) (*term)[0] - SIFT_FIELD_BASE : -1;
		if (s->field >= 0 && s->legacy == NULL && s->seg->fmt < SIFT_SEGFMT_FIELDDL)
			s->legacy = sift_seg_legacy_field_dl(s->seg, s->nf, c->cxt);
		term_open(c);
		live = cursor_fill(c);
	}
	*info = c->found;
	if (!live)
	{
		term_close(c);
		return false;
	}
	park(c);
	return true;
}

bool
sift_seg_cursor_posting(SiftSegCursor *c, SiftKey *key, uint8 *tf, uint16 *dl, const uint8 **rec, uint32 *len)
{
	Stream	   *s = &c->s;

	if (c->parked)
		unpark(c);
	else if (s->w == NULL)
		term_open(c);
	if (!cursor_fill(c))
	{
		term_close(c);
		return false;
	}
	*key = s->w->keys[c->ri];
	*tf = s->w->tf[c->ri];
	*dl = s->w->dl[c->ri];
	if (c->pr)
	{
		*len = s->w->plen[c->ri];
		*rec = s->w->pos + c->poff;
		c->poff += *len;
	}
	else
		*rec = NULL, *len = 0;
	c->ri++;
	return true;
}

void
sift_seg_live_stats(SiftSegment *seg, uint64 *ndocs, uint64 *sum_dl)
{
	SiftSegCursor *c;
	SiftKey		key;
	uint16		dl;
	const uint16 *fdl;

	if (!(seg->entry.flags & SIFT_SEG_DIRTY) || seg->fmt >= SIFT_SEGFMT_LIVEROWS)
	{
		sift_seg_live_totals(seg, ndocs, sum_dl);
		return;
	}
	c = sift_seg_cursor(seg, NULL, NULL, 0);
	*ndocs = *sum_dl = 0;
	while (sift_seg_cursor_doc(c, &key, &dl, &fdl))
	{
		(*ndocs)++;
		*sum_dl += dl;
	}
	sift_seg_cursor_close(c);
}

/*
 * What a merge holds for an input of nsb SBs: the open segment (its header page at most, docmap, SB directory and liveness), its cursor
 * and the least doc cache (the page index of one SB)
 */
Size
sift_seg_input_bytes(uint32 nsb)
{
	return sizeof(SiftSegment) + BLCKSZ + sizeof(DocMap) + (Size) nsb * (sizeof(SiftDocSBRef) + sizeof(uint64) + sizeof(SBDocs *)) +
		sizeof(Live2) + sizeof(SiftSegCursor) + sizeof(SBDocs);
}

/*
 * ... and more for an input that reads a term: the work (a decoded group, a blob read whole, the arrays of a slice at their first size)
 * and the SB its segment reads (its offsets and their live part, its record, rows and liveness region)
 */
Size
sift_seg_reading_bytes(void)
{
	Size		arrays = 256 * (sizeof(sift_tid) + sizeof(SiftKey) + 1 + sizeof(uint16) + sizeof(uint32));
	Size		om = (Size) SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64);

	return sizeof(StreamWork) + SIFT_GRP_BYTES + BLCKSZ + arrays + 2 * om + 3 * BLCKSZ;
}
