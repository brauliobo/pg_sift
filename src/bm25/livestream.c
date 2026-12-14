/*
 * bm25/livestream.c - the live part of a segment streamed: the input of a merge (sift_seg_stream) and the collecting dump.
 */
#include "core/host.h"

#include "bm25/kernels/kernels.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"
#include "core/memtrack.h"

/*
 * The dirty bit of an SB is cached when the segment is first asked for docs, and goes stale when docs are deleted through the
 * same SiftSegment later (the MariaDB merge drops its dead documents first): a segment with a vacuumed doc is dirty in every SB
 */
static void
dirty_everywhere(const SiftSegment *seg, SiftDocChunk *ch)
{
	ch->dirty = (seg->entry.flags & SIFT_SEG_DIRTY) != 0;
}

StaticAssertDecl(64 * (MAXOFF + 1) <= PG_UINT16_MAX, "a quarter of a superblock fits 16-bit slot offsets");

static inline uint32
sbdocs_start(const SBDocs *e, int page)
{
	return e->slots.base[page / 64] + e->slots.start[page];
}

/* The slots of a page are its stored dl row, so slot * bits / 8 is where the row is; each group of 64 pages shares a base for its 16-bit offsets */
static uint32
sbdocs_layout(const DocMap *dm, int bits, SBDocSlots *slots)
{
	uint32		start = 0;
	int			shift = __builtin_ctz(bits);

	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		if (p % 64 == 0)
			slots->base[p / 64] = start;
		slots->start[p] = start - slots->base[p / 64];
		if (dm->ix->rows[p])
			start += SIFT_DL_ROW_BYTES(dm->dlcode, dm->ix->rowlen[p]) * 8 >> shift;
	}
	slots->base[SIFT_PAGEMASK_WORDS] = start;
	slots->start[SIFT_SB_PAGES] = 0;
	return start;
}

static inline uint16
sbdocs_slot_dl(const SBDocs *e, uint32 slot)
{
	switch (e->bits)
	{
		case 4:
			return (e->dl[slot / 2] >> (slot % 2 * 4)) & 15;
		case 8:
			return e->dl[slot];
		default:
			return ((const uint16 *) e->dl)[slot];
	}
}

/* ORs the bits of m into dst from bit pos on */
static inline void
bits_or(uint8 *dst, uint32 pos, uint64 m)
{
	int			sh = pos % 8;

	dst += pos / 8;
	*dst++ |= (uint8) (m << sh);
	for (m = sh ? m >> (8 - sh) : m >> 8; m; m >>= 8)
		*dst++ |= (uint8) m;
}

/* The vacuumed docs of the SB in e->dead: its present docs that are not in its live rows, walked with its present pages */
static bool
sbdocs_mark_dead(SiftSegment *seg, const DocMap *dm, uint32 sb, SBDocs *e)
{
	sift_grp	legacy;
	const sift_grp *g = sift_seg_live_rows(seg, sb, &legacy);
	const uint8 *row = g ? g->off : NULL;
	uint64		any = 0;

	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		const uint64 *present = dm->om + dm->ix->maskidx[p] * SIFT_OFFMASK_WORDS;
		uint64		live[SIFT_OFFMASK_WORDS] = {0};

		if (g && g->pages[p / 64] >> (p % 64) & 1)
		{
			memcpy(live, row, g->w);
			row += g->w;
		}
		if (dm->ix->rows[p] == NULL)
			continue;
		for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
		{
			uint64		m = present[wd] & ~live[wd];

			if (m)
				bits_or(e->dead, sbdocs_start(e, p) + wd * 64, m);
			any |= m;
		}
	}
	return any != 0;
}

/* Room for an entry of size bytes: in the set while it has room (in its reserved share when it has one), else the spare of the cache */
static SBDocs *
sbdocs_room(DocCache *dc, Size size)
{
	DocSet	   *set = dc->set;
	SBDocs	   *e;

	if (set->used + MAXALIGN(size) > set->budget)
	{
		doccache_release(dc);
		return dc->spare = MemoryContextAlloc(dc->mcxt, size);
	}
	e = set->share ? (SBDocs *) (set->share + set->used) : MemoryContextAlloc(set->entries, size);
	set->used += MAXALIGN(size);
	return e;
}

/* The docs of an SB: the entry, its dl rows as the segment stores them and their vacuumed bits in one allocation, which the set counts */
static SBDocs *
sbdocs_build(DocCache *dc, uint32 sb)
{
	SiftSegment *seg = dc->seg;
	SiftDocChunk ch;
	DocMap	   *dm;
	SBDocSlots	slots;
	int			bits;
	uint32		total;
	Size		dllen,
				deadlen;
	SBDocs	   *e;

	if (!sift_seg_docs(seg, sb, &ch))
		corrupt(seg, "A posting lies in SB %u, which has no docs.", sb);
#ifdef SIFT_TESTING
	sift_post_stats.stream_docs += ch.ndocs;
#endif
	dirty_everywhere(seg, &ch);
	dm = indexed(seg, &ch);
	bits = SIFT_DL_CODE_BITS(dm->dlcode);
	total = sbdocs_layout(dm, bits, &slots);
	dllen = (Size) total * bits / 8;
	deadlen = ch.dirty ? (total + 7) / 8 : 0;
	/* check-memory: allow the docs of one superblock (at most 256 pages of 291 rows) */
	e = sbdocs_room(dc, sizeof(SBDocs) + dllen + deadlen);
	e->dc = dc;
	e->slots = slots;
	e->bits = bits;
	e->dl = (uint8 *) (e + 1);
	e->dead = e->dl + dllen;
	memcpy(e->dl, dm->row0, dllen);
	memset(e->dead, 0, deadlen);
	if (!ch.dirty || !sbdocs_mark_dead(seg, dm, sb, e))
		e->dead = NULL;
	e->sb = sb;
	return e;
}

SBDocs *
sbdocs_get(DocCache *dc, uint32 sb)
{
	DocSet	   *set = dc->set;
	SBDocs	  **bucket = &set->buckets[((uint64) sb * UINT64CONST(0x9e3779b1) + dc->seg->entry.gen) % set->nbuckets];
	SBDocs	   *e;

	for (e = *bucket; e; e = e->collision)
		if (e->dc == dc && e->sb == sb)
			return e;
	if (dc->spare && dc->spare->sb == sb)
		return dc->spare;
	e = sbdocs_build(dc, sb);
	if (e != dc->spare)
	{
		e->collision = *bucket;
		*bucket = e;
	}
	if (set != &dc->own)
		sift_seg_release_sb(dc->seg);
	return e;
}

/* Frees the spare entry: a merge input gives it back when its term ends, so that only the inputs reading a term hold one */
void
doccache_release(DocCache *dc)
{
	if (dc->spare)
		pfree(dc->spare);
	dc->spare = NULL;
}

/* The dl of the doc with this key, vacuumed or not; a posting of a doc the SB does not have is corruption */
uint16
sbdocs_raw(DocCache *dc, const SBDocs *e, SiftKey key, uint32 *slot)
{
	int			page = sift_key_block(key) & (SIFT_SB_PAGES - 1),
				off = (key & 0xFFFF) - 1;
	uint16		dl = 0;

	if (off >= 0 && (uint32) off < sbdocs_start(e, page + 1) - sbdocs_start(e, page))
		dl = sbdocs_slot_dl(e, *slot = sbdocs_start(e, page) + off);
	if (dl == 0)
		corrupt(dc->seg, "Posting (%u,%u) is not a doc of the segment.", sift_key_block(key), (uint32) (key & 0xFFFF));
	return dl;
}

/* The dl of the doc with this key, 0 when it was vacuumed */
static uint16
sbdocs_dl(DocCache *dc, const SBDocs *e, SiftKey key)
{
	uint32		slot;
	uint16		dl = sbdocs_raw(dc, e, key, &slot);

	return e->dead && (e->dead[slot / 8] >> (slot % 8) & 1) ? 0 : dl;
}

/* Cap the reserved slab below MaxAllocSize so large maintenance_work_mem neither overflows palloc nor reserves gigabytes eagerly */
#define DOCSET_MAX_RESERVE	((Size) 16 << 20)

/* A set of entries within budget bytes, its buckets included; one that reserves them holds its entries in that share from the start */
static void
docset_init(DocSet *set, MemoryContext mcxt, Size budget, bool reserve)
{
	Size		n = Min(4096, Max(1, budget / sizeof(SBDocs)));
	bool		use_share = reserve && budget <= DOCSET_MAX_RESERVE;

	*set = (DocSet) {.budget = budget,.entries = mcxt,.nbuckets = n,.used = MAXALIGN(n * sizeof(SBDocs *))};
	set->share = use_share ? MemoryContextAlloc(mcxt, Max(budget, set->used)) : NULL;
	set->buckets = use_share ? (SBDocs **) set->share : MemoryContextAlloc(mcxt, n * sizeof(SBDocs *));
	memset(set->buckets, 0, n * sizeof(SBDocs *));
}

void
doccache_init(DocCache *dc, SiftSegment *seg, MemoryContext mcxt, Size budget, DocSet *shared)
{
	*dc = (DocCache) {.seg = seg,.mcxt = shared ? shared->entries : mcxt,.set = shared ? shared : &dc->own};
	if (!shared && budget > 0)
		docset_init(&dc->own, mcxt, budget, false);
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
	DocSet		docs;			/* the doc caches of the cursors */
	StreamWork *free;
	int			made;
	int			want;			/* peak overlap of the readers' superblock ranges */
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
sift_seg_readers(Size budget, int depth)
{
	SiftSegReaders *pool = palloc0(sizeof(SiftSegReaders));

	pool->cxt = CurrentMemoryContext;
	pool->want = depth;
	/* The entries kept fill a share reserved up front, so that the memory of a merge does not follow the SBs of its inputs; a spare is an allocation of its own, given back when its term ends */
	docset_init(&pool->docs, AllocSetContextCreate(CurrentMemoryContext, "sift doc cache", 0, 1024, 1024), budget, true);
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
	uint64		mask[4] = {0};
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
stream_slice_add(Stream *s, const sift_grp *g, const SBDocs *e, int w, uint32 rank, uint32 group_rank, SiftPosReader *pr)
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
		else if (s->sink == NULL)
			sw->plen[s->n] = group_rank + rank + j;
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
stream_live_count(Stream *s, SiftPostingCursor *c)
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
				buffered = s->dirty && !haspos && info->df <= STREAM_POSTINGS;
	SiftPosReader *pr = haspos ? sift_post_pos_reader(c, s->w->tcxt) : NULL;
	SiftTermInfo live = *info;

	s->field = s->sink->field_posting_dl && SIFT_FIELD_TERM(term[0], s->nf) ? (unsigned char) term[0] - SIFT_FIELD_BASE : -1;
	/* the df of a term goes first: known, counted, or (a small term of a vacuumed segment) that of its buffered postings */
	if (s->dirty && !buffered)
		live.df = stream_live_count(s, c);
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
				rank += stream_slice_add(s, g, docs, w, rank, 0, pr);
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

	doccache_init(&s.dc, seg, cxt, sink->term ? budget : 0, NULL);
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
	uint32		group_rank;		/* first posting of the current group in the term */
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
	doccache_init(&s->dc, seg, cxt, 0, pool ? &pool->docs : NULL);
	c->page = SIFT_SB_PAGES;
	c->wd = SIFT_OFFMASK_WORDS;
	c->next_sb = seg->hdr->sb_lo;
	if (pool)
		c->dit = sift_dict_iter(seg->dict, lo, lolen, cxt);
	MemoryContextSwitchTo(old);
	return c;
}

static StreamWork *
work_take(SiftSegReaders *pool)
{
	StreamWork *w = pool->free;

	if (w)
		pool->free = w->next;
	else
	{
		SIFT_INVARIANT(pool->made < pool->want, "sift: merge inputs exceed their planned overlap depth");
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

	s->w = work_take(c->pool);
	c->pc = sift_post_open_stream(&s->seg->sr, &c->found, s->w->tcxt);
	c->pr = NULL;
	s->n = c->ri = c->group_rank = 0;
	c->g = NULL;
}

/* Gives the work and the spare docs back when the term ends. */
static void
term_close(SiftSegCursor *c)
{
	if (c->s.w)
		work_give(c->pool, c->s.w);
	doccache_release(&c->s.dc);
	c->s.w = NULL;
	c->pc = NULL;
	c->pr = NULL;
}

void
sift_seg_cursor_close(SiftSegCursor *c)
{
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
		if (seg->first_live == 0)
			seg->first_live = *key;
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
		if (c->g == NULL || c->w == STREAM_SLICES)
		{
			if (c->g)
				c->group_rank += c->rank;
			CHECK_FOR_INTERRUPTS();
			if ((c->g = sift_next(sift_post_cursor(c->pc))) == NULL)
				return false;
			stream_group_tf(s, c->pc, c->g);
			c->w = 0;
			c->rank = 0;
		}
		c->rank += stream_slice_add(s, c->g, sbdocs_get(&s->dc, c->g->gid), c->w++, c->rank, c->group_rank, NULL);
	}
	return true;
}

/* Read dictionary entries independently of the posting cursors. */
bool
sift_seg_cursor_term(SiftSegCursor *c, const char **term, int *len, SiftTermInfo *info)
{
	Stream	   *s = &c->s;

	SIFT_INVARIANT(s->w == NULL, "sift: a merge input left its postings unread");
	while (sift_dict_iter_next(c->dit, term, len, &c->found))
	{
		bool		live = true;

		s->field = SIFT_FIELD_TERM((*term)[0], s->nf) ? (unsigned char) (*term)[0] - SIFT_FIELD_BASE : -1;
		if (s->dirty && !(c->found.flags & SIFT_TERM_POS))
		{
			/* A dead term without positions must not drop the live inputs' positions. */
			term_open(c);
			live = stream_live_count(s, c->pc) != 0;
			term_close(c);
		}
		if (live)
		{
			*info = c->found;
			return true;
		}
	}
	return false;
}

bool
sift_seg_cursor_posting(SiftSegCursor *c, SiftKey *key, uint8 *tf, uint16 *dl, const uint8 **rec, uint32 *len)
{
	Stream	   *s = &c->s;

	if (s->w == NULL)
	{
		if (s->field >= 0 && s->legacy == NULL && s->seg->fmt < SIFT_SEGFMT_FIELDDL)
			s->legacy = sift_seg_legacy_field_dl(s->seg, s->nf, c->cxt);
		term_open(c);
	}
	if (!cursor_fill(c))
	{
		term_close(c);
		return false;
	}
	*key = s->w->keys[c->ri];
	*tf = s->w->tf[c->ri];
	*dl = s->w->dl[c->ri];
	if (c->found.flags & SIFT_TERM_POS)
	{
		if (c->pr == NULL)
			c->pr = sift_post_pos_reader(c->pc, s->w->tcxt);
		*rec = sift_post_pos_record(c->pr, s->w->plen[c->ri], len);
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
 * What a merge holds for an input: the open segment (its header page at most, docmap, SB directory and liveness), its cursor
 * and the least doc cache (the page index of one SB)
 */
Size
sift_seg_input_bytes(void)
{
	return sizeof(SiftSegment) + BLCKSZ + sizeof(DocMap) + SIFT_DOCDIR_WINDOW * sizeof(SiftDocSBRef) + SIFT_DOCDIR_RANKS * sizeof(uint64) +
		sizeof(Live2) + sizeof(SiftSegCursor) + sizeof(SBDocs) + BLCKSZ;
}

/* ... and more for an input that reads a term: the work (a decoded group, a blob read whole, the arrays of a slice at their first size) */
Size
sift_seg_term_bytes(void)
{
	return sizeof(StreamWork) + SIFT_GRP_BYTES + BLCKSZ + 256 * (sizeof(sift_tid) + sizeof(SiftKey) + 1 + sizeof(uint16) + sizeof(uint32));
}

/*
 * ... or for an input that reads the docs of an SB: its offsets and their live part, its record, rows and liveness region. A term's reader
 * holds them only while it builds the doc cache entry of the SB.
 */
Size
sift_seg_sb_bytes(void)
{
	return sizeof(DocIndex) + 2 * (Size) SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64) + 3 * BLCKSZ;
}
