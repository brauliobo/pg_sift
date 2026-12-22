/*
 * bm25/prefix.c - the documents of a leaf with more terms than sift.max_expansions.
 *
 * Such a leaf cannot be an OR of cursors with one score weight per term, which is what a leaf with
 * few expansions is (and why those are limited). It is read as the one term the index would hold
 * with prefix_index >= its length: the documents that have a word the leaf matches (starting with
 * it, for a prefix), tf the number of those words (what an edge n-gram analyzer indexes). The postings of every expanded term are
 * gathered per superblock, merged in key order and encoded as the blob of a regular term, in memory,
 * so the cursors, bounds and scoring of the ranker need no special case. The cost is the postings of
 * the expansion, read once per segment and bind, unless a recent bind of this backend left the blob in
 * the cache: a segment never changes (its liveness is applied by the readers), so its generation names
 * the blob for good.
 */
#include "core/host.h"

#include "bm25/kernels/kernels.h"
#include "bm25/prefix.h"
#include "core/cachebudget.h"
#include "core/damage.h"
#include "core/fmv.h"
#include "core/memtrack.h"
#include "core/cmp.h"

/* A posting's slot in its superblock: page * 512 + offset - 1 */
#define SLOT_BITS		17
#define SLOT_OFFS		512
#define SLOT(key)		((uint32) ((((key) >> 16) & (SIFT_SB_PAGES - 1)) * SLOT_OFFS + ((key) & 0xFFFF) - 1))

/* The superblocks of a segment are kept in chunks that are made when a posting first lands in one: a sparse segment takes memory for the superblocks it has postings in, not for its span */
#define SB_CHUNK		256

/* A superblock with at most this many postings is merged by sorting them; a denser one in the table of slots */
#define UNION_SPARSE_MAX	2048

/* Superblock-range BufFile partitions used when gathered postings exceed the budget */
#define SPILL_PARTS			16
#define SPILL_IO_CAP		1024

typedef struct SpillRec
{
	uint32		gid;
	uint32		val;			/* SLOT(key) << 8 | tf */
} SpillRec;

typedef struct SpillPart
{
	uint32		lo;
	uint32		hi;
	uint64		n;
	BufFile    *file;
} SpillPart;

/* The postings gathered for one superblock, slot << 8 | tf, in arrival order */
typedef struct SbPostings
{
	uint32	   *e;
	uint32		n;
	uint32		cap;
} SbPostings;

/*
 * One dictionary scan over the expansion's terms gathers what fits the budget in u->sb; past the
 * budget it spills into superblock-range BufFile partitions so each matching term's posting blob
 * is opened strictly once. Each partition is then emitted directly (single dense SB via acc) or
 * gathered in u->sb (or re-partitioned if still over budget).
 */
typedef struct Union
{
	SiftSegment *seg;
	SiftTermMatcher *m;
	bool		scoring;
	uint8		min_bound;		/* the terms with a smaller bound are left out */
	uint8		left_out;		/* the largest bound of those */
	MemoryContext cx;			/* the gathered postings */
	MemoryContext tcxt;			/* the cursor of one term */
	SbPostings **sb;			/* the chunks of [sb_lo .. sb_hi] of the segment, NULL where no posting landed */
	uint64		total;			/* postings of the pass */
	bool		any;			/* some superblock was built */
	SiftPostingWriter *w;		/* begun by the first one */
	int			field;
	const SiftScoreRef *ref;
	uint64		budget;			/* postings a pass may gather */
	uint32		from;			/* the superblocks of the pass */
	uint32		to;
	uint8	   *acc;			/* tf of every slot of the superblock being merged (a dense one), made by the first */
	uint64		dirty[(1 << SLOT_BITS) / 64 / 64];	/* the blocks of 64 slots of acc that hold a tf */
	bool		spilled;		/* over budget: postings go to parts */
	uint64		nterms;			/* dictionary terms matched by m in this segment */
	SpillPart  *parts;
	int			nparts;
	uint32		width;			/* superblocks per partition */
	sift_tid   *tids;
	uint8	   *tf;
	SiftKey    *keys;			/* the merged superblock: allocated by the first */
	uint8	   *mtf;
	uint16	   *dl;
	uint32		keycap;			/* entries of keys, mtf and dl */
	uint32		tidcap;			/* entries of tids and tf */
} Union;

int			sift_prefix_gather_kb = 131072;

#ifdef SIFT_TESTING
SiftPrefixStats sift_prefix_stats;
#define UNION_STAT(cond, f, v)	do { if (cond) sift_prefix_stats.f = (v); } while (0)
#else
#define UNION_STAT(cond, f, v)	((void) 0)
#endif

static void
corrupt_union(const SiftSegment *seg, const char *what)
{
	SIFT_DAMAGE_INDEX(seg->index, errmsg("index \"%s\" is corrupted: segment %llu: %s", RelationGetRelationName(seg->index),
					(unsigned long long) seg->entry.gen, what));
}

static inline void
union_check(const Union *u, uint32 gid, SiftKey key)
{
	const SiftSegHeaderData *h = u->seg->hdr;

	if (gid < h->sb_lo || gid > h->sb_hi || (key & 0xFFFF) == 0 || (key & 0xFFFF) > SLOT_OFFS)
		corrupt_union(u->seg, "a posting lies outside the segment's superblocks or has no offset");
}

static void *
union_regrow(Union *u, void *p, Size n)
{
	SIFT_REGROW_IN(u->cx, p, n);
	return p;
}

/* MEM[MEM-BM25-01]: prefix union_build scratch (128KB acc + 1.49MB tid/tf/key arrays; 128MB gather cap) */
/* The postings of a group of n: the arrays of one group's decode start at 256 and grow to what a group needs (their content is not kept) */
static void
union_group_scratch(Union *u, uint32 n)
{
	if (n <= u->tidcap)
		return;
	if (u->tids)
	{
		pfree(u->tids);
		pfree(u->tf);
	}
	u->tidcap = Min(Max(n, 256), SIFT_GRP_MAXTIDS);
	u->tids = MemoryContextAlloc(u->cx, (Size) u->tidcap * sizeof(sift_tid));
	u->tf = MemoryContextAlloc(u->cx, u->tidcap + SIFT_KERN_PAD);
}

/* The arrays of a merged superblock of n postings; dl is zero, the one dl of a union that does not score */
static void
union_merge_scratch(Union *u, uint32 n)
{
	if (n <= u->keycap)
		return;
	if (u->keys)
	{
		pfree(u->keys);
		pfree(u->mtf);
		pfree(u->dl);
	}
	u->keycap = Min(Max(n, 2048), SIFT_GRP_MAXTIDS);
	u->keys = MemoryContextAlloc(u->cx, (Size) u->keycap * sizeof(SiftKey));
	u->mtf = MemoryContextAlloc(u->cx, u->keycap);
	u->dl = MemoryContextAllocZero(u->cx, (Size) u->keycap * sizeof(uint16));
}

static inline SbPostings *
union_sb(const Union *u, uint32 gid)
{
	uint32		i = gid - u->seg->hdr->sb_lo;

	return u->sb[i / SB_CHUNK] ? &u->sb[i / SB_CHUNK][i % SB_CHUNK] : NULL;
}

static SbPostings *
union_sb_make(Union *u, uint32 gid)
{
	uint32		i = gid - u->seg->hdr->sb_lo;

	if (u->sb[i / SB_CHUNK] == NULL)
		u->sb[i / SB_CHUNK] = MemoryContextAllocZero(u->cx, SB_CHUNK * sizeof(SbPostings));
	return &u->sb[i / SB_CHUNK][i % SB_CHUNK];
}

static inline bool
union_direct(const Union *u)
{
	return u->from == u->to;
}

static inline void
union_max(Union *u, uint32 slot, uint8 tf)
{
	if (u->acc == NULL)
		u->acc = MemoryContextAllocZero(u->cx, 1 << SLOT_BITS);
	u->acc[slot] = u->scoring ? Max(u->acc[slot], tf) : 1;
	u->dirty[slot >> 12] |= UINT64CONST(1) << ((slot >> 6) & 63);
}

static void
union_gather(Union *u, uint32 gid, uint32 val)
{
	SbPostings *b = union_sb_make(u, gid);

	u->total++;
	if (b->n == b->cap)
	{
		b->cap = Max(64, 2 * b->cap);
		b->e = union_regrow(u, b->e, b->cap * sizeof(uint32));
	}
	b->e[b->n++] = val;
}

/* Gathers a posting of the window (its tf is merged on the spot in a window of one superblock) */
static void
union_add(Union *u, uint32 gid, SiftKey key, uint8 tf)
{
	union_check(u, gid, key);
	if (gid < u->from || gid > u->to)
		return;
	if (union_direct(u))
	{
		u->total++;
		union_max(u, SLOT(key), tf);
		return;
	}
	union_gather(u, gid, SLOT(key) << 8 | tf);
}

static void
spill_init(uint32 lo, uint32 hi, SpillPart **out, int *nparts, uint32 *width)
{
	uint32		span = hi - lo + 1,
				w = (span + SPILL_PARTS - 1) / SPILL_PARTS;
	int			n = (int) ((span + w - 1) / w);
	SpillPart  *p = palloc0(n * sizeof(SpillPart));

	for (int i = 0; i < n; i++)
	{
		p[i].lo = lo + (uint32) i * w;
		p[i].hi = Min(hi, p[i].lo + w - 1);
	}
	*out = p;
	*nparts = n;
	*width = w;
}

static void
spill_write(SpillPart *p, const SpillRec *recs, uint32 n)
{
	if (n == 0)
		return;
	if (p->file == NULL)
		p->file = BufFileCreateTemp(false);
	BufFileWrite(p->file, recs, (Size) n * sizeof(SpillRec));
	p->n += n;
}

/* Over budget: spills gathered postings into superblock-range BufFile partitions and frees u->sb. */
static void
union_spill_start(Union *u)
{
	const SiftSegHeaderData *h = u->seg->hdr;
	uint32		lo_off = u->from - h->sb_lo,
				hi_off = u->to - h->sb_lo;
	uint32		c0 = lo_off / SB_CHUNK,
				c1 = hi_off / SB_CHUNK;
	SpillRec	buf[SPILL_IO_CAP];

	UNION_STAT(u->total > sift_prefix_stats.peak, peak, u->total);
	spill_init(u->from, u->to, &u->parts, &u->nparts, &u->width);
	for (uint32 c = c0; c <= c1; c++)
	{
		uint32		i0,
					i1;

		if (u->sb[c] == NULL)
			continue;
		i0 = Max(c * SB_CHUNK, lo_off);
		i1 = Min(hi_off + 1, (c + 1) * SB_CHUNK);
		for (uint32 i = i0; i < i1; i++)
		{
			SbPostings *b = &u->sb[c][i % SB_CHUNK];
			uint32		gid = h->sb_lo + i;
			SpillPart  *sp = &u->parts[(gid - u->from) / u->width];

			for (uint32 j = 0; j < b->n;)
			{
				uint32		k = Min(b->n - j, SPILL_IO_CAP);

				for (uint32 r = 0; r < k; r++)
					buf[r] = (SpillRec) {.gid = gid, .val = b->e[j + r]};
				spill_write(sp, buf, k);
				j += k;
			}
			if (b->e)
				pfree(b->e);
		}
		pfree(u->sb[c]);
		u->sb[c] = NULL;
	}
	u->total = 0;
	u->spilled = true;
}

/* The postings of one matching term, opened strictly once and spilled by superblock range past budget. */
static void
union_postings(Union *u, const SiftTermInfo *info)
{
	SiftPostingCursor *c;
	sift_cur   *cur;
	SpillRec	buf[SPILL_IO_CAP];

	if (info->flags & SIFT_TERM_INLINE)
	{
		if (!u->spilled && !union_direct(u) && (u->total + info->df) * sizeof(uint32) > u->budget)
			union_spill_start(u);
		for (uint32 i = 0; i < info->df; i++)
		{
			SiftKey		key = info->inline_keys[i];
			uint32		gid = SIFT_GID(key);
			uint8		tf = u->scoring ? info->inline_tf[i] : 1;

			union_check(u, gid, key);
			if (gid < u->from || gid > u->to)
				continue;
			if (u->spilled)
			{
				SpillRec	rec = {.gid = gid, .val = SLOT(key) << 8 | tf};

				spill_write(&u->parts[(gid - u->from) / u->width], &rec, 1);
			}
			else
				union_add(u, gid, key, tf);
		}
		return;
	}
	c = sift_post_open(&u->seg->sr, info, u->tcxt);
	sift_sr_unlock(&u->seg->sr);
	cur = sift_post_cursor(c);
	for (const sift_grp *g = sift_seek(cur, u->from); g && g->gid <= u->to; g = sift_next(cur))
	{
		uint64		n = sift_grp_count(g);
		uint32		k;

		CHECK_FOR_INTERRUPTS();
		if (!u->spilled && !union_direct(u) && (u->total + n) * sizeof(uint32) > u->budget)
			union_spill_start(u);
		union_group_scratch(u, n);
		k = sift_grp_tids(g, NULL, u->tids);
		if (u->scoring)
			sift_post_group_tf(c, u->tf);
		if (u->spilled)
		{
			SpillPart  *sp;

			union_check(u, g->gid, 1);
			sp = &u->parts[(g->gid - u->from) / u->width];
			for (uint32 j = 0; j < k;)
			{
				uint32		m = Min(k - j, SPILL_IO_CAP);

				for (uint32 r = 0; r < m; r++)
				{
					SiftKey		key = u->tids[j + r];
					uint8		tf = u->scoring ? u->tf[j + r] : 1;

					union_check(u, g->gid, key);
					buf[r] = (SpillRec) {.gid = g->gid, .val = SLOT(key) << 8 | tf};
				}
				spill_write(sp, buf, m);
				j += m;
			}
		}
		else
		{
			for (uint32 j = 0; j < k; j++)
				union_add(u, g->gid, u->tids[j], u->scoring ? u->tf[j] : 1);
		}
	}
	MemoryContextReset(u->tcxt);
}

static bool
union_term(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	Union	   *u = arg;

	if (!sift_matcher_match(u->m, term, len))
		return true;
	u->nterms++;
	if (info->max_bound < u->min_bound)
	{
		u->left_out = Max(u->left_out, info->max_bound);
		return true;
	}
	union_postings(u, info);
	return true;
}

/* The dl of every key (ascending, all in superblock gid) from the docmap */
static void
union_dl(Union *u, uint32 gid, const SiftKey *keys, int n, uint16 *dl)
{
	SiftDocChunk dc;

	if (!sift_seg_docs(u->seg, gid, &dc))
		corrupt_union(u->seg, "a posting lies in a superblock without documents");
	for (int j = 0; j < n;)
	{
		BlockNumber blk = sift_key_block(keys[j]);
		uint64		present[SIFT_OFFMASK_WORDS];
		const uint16 *row;
		int			page = blk & (SIFT_SB_PAGES - 1);

		sift_seg_page(u->seg, &dc, page, present, &row);
		if (u->field)
		{
			const uint16 *rows[SIFT_BLK_PAGES];
			int			pg = page % SIFT_BLK_PAGES;

			sift_seg_block_field_dl(u->seg, &dc, page / SIFT_BLK_PAGES, 1U << pg, u->field - 1, rows);
			row = rows[pg];
		}
		for (; j < n && sift_key_block(keys[j]) == blk; j++)
		{
			int			off = (int) (keys[j] & 0xFFFF) - 1;

			if (row == NULL || off < 0 || off >= SIFT_OFFMASK_WORDS * 64 || !((present[off / 64] >> (off % 64)) & 1))
				corrupt_union(u->seg, "a posting is not a document of the segment");
			dl[j] = row[off];
		}
	}
}

/* The postings of docs that VACUUM has not removed: a vacuumed doc counts in no df and no score, as in the merged segment */
static int
union_live(Union *u, SiftKey *keys, uint8 *tf, int n)
{
	int			k = 0;

	for (int i = 0; i < n; i++)
		if (sift_seg_key_live(u->seg, keys[i]))
		{
			keys[k] = keys[i];
			tf[k++] = tf[i];
		}
	return k;
}

/* Moves the nonzero slots of acc (the tf of every slot of a superblock) to keys and tf in slot order and zeroes them; returns their number: only the blocks that hold a tf are read */
static uint32
drain_acc(Union *u, SiftKey *keys, uint8 *tf, SiftKey base)
{
	uint32		n = 0;

	for (int w = 0; w < (int) lengthof(u->dirty); w++)
	{
		for (uint64 m = u->dirty[w]; m != 0; m &= m - 1)
		{
			uint32		blk = (w * 64 + pg_rightmost_one_pos64(m)) * 64;

			for (uint32 slot = blk; slot < blk + 64; slot++)
			{
				if (u->acc[slot] == 0)
					continue;
				keys[n] = base | (SiftKey) (slot / SLOT_OFFS) << 16 | (slot % SLOT_OFFS + 1);
				tf[n++] = u->acc[slot];
				u->acc[slot] = 0;
			}
		}
		u->dirty[w] = 0;
	}
	return n;
}

/* The postings of a sparse superblock sorted by slot and tf, the best tf of a slot last: one pass keeps it */
static uint32
sparse_merge(Union *u, SbPostings *b, SiftKey *keys, uint8 *tf, SiftKey base)
{
	uint32		n = 0;

	qsort(b->e, b->n, sizeof(uint32), sift_cmp_u32);
	for (uint32 j = 0; j < b->n;)
	{
		uint32		slot = b->e[j] >> 8;
		uint8		best = b->e[j] & 0xFF;

		while (++j < b->n && b->e[j] >> 8 == slot)
			best = b->e[j] & 0xFF;
		keys[n] = base | (SiftKey) (slot / SLOT_OFFS) << 16 | (slot % SLOT_OFFS + 1);
		tf[n++] = u->scoring ? best : 1;
	}
	return n;
}

/*
 * Merges the superblock's postings into the writer, in key order: a document that has several words
 * keeps their best tf. The slots are merged in a dense array, which the scan also clears.
 */
static void
union_emit(Union *u, uint32 gid)
{
	SbPostings *b = union_sb(u, gid);
	int			n = 0;

	SiftKey    *keys;
	uint8	   *tf;

	if (b == NULL ? !union_direct(u) : b->n == 0 && !union_direct(u))
		return;
	union_merge_scratch(u, b != NULL && b->n <= UNION_SPARSE_MAX ? b->n : SIFT_GRP_MAXTIDS);
	keys = u->keys;
	tf = u->mtf;
	if (b != NULL && b->n <= UNION_SPARSE_MAX)
		n = sparse_merge(u, b, keys, tf, (SiftKey) gid << (SIFT_SB_SHIFT + 16));
	else
	{
		for (uint32 j = 0; b != NULL && j < b->n; j++)
			union_max(u, b->e[j] >> 8, b->e[j] & 0xFF);
		n = u->acc ? drain_acc(u, keys, tf, (SiftKey) gid << (SIFT_SB_SHIFT + 16)) : 0;
	}
	if (b != NULL)
	{
		if (b->e)
			pfree(b->e);
		b->e = NULL;
		b->n = 0;
	}
	if (sift_seg_sb_dirty(u->seg, gid))
		n = union_live(u, keys, tf, n);
	if (n == 0)
		return;
	if (u->scoring)
		union_dl(u, gid, keys, n, u->dl);
	if (u->w == NULL)
	{
		u->w = sift_postw_begin(NULL, u->ref, u->cx);
		sift_postw_field(u->w, u->field - 1);
	}
	sift_postw_add(u->w, keys, tf, u->dl, n, NULL, NULL);
	u->any = true;
}

static void
union_scan(Union *u, uint32 from, uint32 to)
{
	u->from = from;
	u->to = to;
	u->total = 0;
	UNION_STAT(true, passes, sift_prefix_stats.passes + 1);
	UNION_STAT(true, dict_scans, sift_prefix_stats.dict_scans + 1);
	sift_dict_scan_matcher(u->seg->dict, u->m, union_term, u);
	sift_sr_release(&u->seg->sr);
	UNION_STAT(!union_direct(u) && !u->spilled && u->total > sift_prefix_stats.peak, peak, u->total);
}

static void
union_emit_range(Union *u, uint32 lo, uint32 hi)
{
	uint32		sb_lo = u->seg->hdr->sb_lo;
	uint32		c0 = (lo - sb_lo) / SB_CHUNK,
				c1 = (hi - sb_lo) / SB_CHUNK;

	for (uint32 gid = lo; gid <= hi; gid++)
		union_emit(u, gid);
	for (uint32 c = c0; c <= c1; c++)
		if (u->sb[c] != NULL)
		{
			pfree(u->sb[c]);
			u->sb[c] = NULL;
		}
}

static void
spill_repart(SpillPart *sp, SpillPart **sub, int *nsub)
{
	SpillRec	buf[SPILL_IO_CAP];
	SpillRec	out[SPILL_PARTS][64];
	uint32		nout[SPILL_PARTS] = {0};
	uint32		subw;
	uint64		rem = sp->n;

	spill_init(sp->lo, sp->hi, sub, nsub, &subw);
	while (rem > 0)
	{
		uint32		n = (uint32) Min(rem, SPILL_IO_CAP);

		BufFileReadExact(sp->file, buf, (Size) n * sizeof(SpillRec));
		for (uint32 i = 0; i < n; i++)
		{
			int			idx = (int) ((buf[i].gid - sp->lo) / subw);

			out[idx][nout[idx]++] = buf[i];
			if (nout[idx] == lengthof(out[0]))
			{
				spill_write(&(*sub)[idx], out[idx], nout[idx]);
				nout[idx] = 0;
			}
		}
		rem -= n;
	}
	for (int i = 0; i < *nsub; i++)
		if (nout[i] > 0)
			spill_write(&(*sub)[i], out[i], nout[i]);
	BufFileClose(sp->file);
	sp->file = NULL;
}

static void
union_emit_parts(Union *u, SpillPart *parts, int nparts)
{
	SpillRec	buf[SPILL_IO_CAP];

	check_stack_depth();
	for (int p = 0; p < nparts; p++)
	{
		SpillPart  *sp = &parts[p];
		uint64		rem = sp->n;

		CHECK_FOR_INTERRUPTS();
		if (rem == 0)
			continue;
		SIFT_INVARIANT(BufFileSeek(sp->file, 0, 0, SEEK_SET) == 0, "sift: could not rewind prefix spill");
		if (sp->lo < sp->hi && rem * sizeof(uint32) > u->budget)
		{
			SpillPart  *sub;
			int			nsub;

			spill_repart(sp, &sub, &nsub);
			union_emit_parts(u, sub, nsub);
			pfree(sub);
			continue;
		}
		u->from = sp->lo;
		u->to = sp->hi;
		u->total = 0;
		UNION_STAT(true, passes, sift_prefix_stats.passes + 1);
		UNION_STAT(true, windows, sift_prefix_stats.windows + 1);
		if (sp->lo == sp->hi && rem * sizeof(uint32) > u->budget)
		{
			UNION_STAT(u->seg->hdr->sb_lo != u->seg->hdr->sb_hi, direct, sift_prefix_stats.direct + 1);
			while (rem > 0)
			{
				uint32		n = (uint32) Min(rem, SPILL_IO_CAP);

				BufFileReadExact(sp->file, buf, (Size) n * sizeof(SpillRec));
				for (uint32 i = 0; i < n; i++)
					union_max(u, buf[i].val >> 8, buf[i].val & 0xFF);
				rem -= n;
			}
			BufFileClose(sp->file);
			sp->file = NULL;
			union_emit(u, sp->lo);
		}
		else
		{
			while (rem > 0)
			{
				uint32		n = (uint32) Min(rem, SPILL_IO_CAP);

				BufFileReadExact(sp->file, buf, (Size) n * sizeof(SpillRec));
				for (uint32 i = 0; i < n; i++)
					union_gather(u, buf[i].gid, buf[i].val);
				rem -= n;
			}
			BufFileClose(sp->file);
			sp->file = NULL;
			UNION_STAT(u->total > sift_prefix_stats.peak, peak, u->total);
			union_emit_range(u, sp->lo, sp->hi);
		}
	}
}

static const uint8 *
union_build(SiftSegment *seg, SiftTermMatcher *m, const SiftScoreRef *ref, bool scoring, int min_bound,
			uint32 sb_lo, uint32 sb_hi, MemoryContext mcxt, SiftTermInfo *info, uint8 *left_out, uint64 *nterms_out)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift prefix union");
	MemoryContext old = MemoryContextSwitchTo(cx);
	Union		u = {.seg = seg,.m = m,.scoring = scoring,.min_bound = min_bound,.cx = cx,.ref = ref,
					 .budget = (uint64) Max(Min(sift_prefix_gather_kb, work_mem / 2), 1) * 1024};
	const SiftSegHeaderData *h = seg->hdr;
	const uint8 *blob = NULL;

	u.tcxt = sift_mem_allocset_create(cx, "sift prefix term");
	u.sb = palloc0(((h->sb_hi - h->sb_lo + SB_CHUNK) / SB_CHUNK) * sizeof(SbPostings *));
	memset(info, 0, sizeof(SiftTermInfo));
	{
		const char *lo,
				   *hi;
		int			lolen,
					hilen;

		sift_matcher_bounds(m, &lo, &lolen, &hi, &hilen);
		u.field = lolen > 0 && SIFT_FIELD_TERM(lo[0], sift_seg_nfields(seg)) ? (unsigned char) lo[0] - SIFT_FIELD_BASE + 1 : 0;
	}
	union_scan(&u, sb_lo, sb_hi);
	if (u.spilled)
		union_emit_parts(&u, u.parts, u.nparts);
	else if (union_direct(&u))
		union_emit(&u, sb_lo);
	else
		union_emit_range(&u, sb_lo, sb_hi);
	if (u.any)
		blob = sift_postw_end_term_mem(u.w, info, mcxt);
	info->ldf = info->df;		/* the union holds live docs only */
	info->slot = -1;
	if (left_out)
		*left_out = u.left_out;
	if (nterms_out)
		*nterms_out = u.nterms;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return blob;
}

/* A blob is named by the segment (index file and generation), superblock span, and the term it stands for */
typedef struct CacheKey
{
	RelFileLocator rel;
	uint64		gen;
	BlockNumber header_blk;
	uint64		live_ndocs;		/* the union holds live docs only: another VACUUM makes another blob */
	uint32		sb_lo;
	uint32		sb_hi;
	uint16		keylen;
	bool		scoring;
	uint8		min_bound;		/* the union leaves the terms with a smaller bound out: 0 is the union of all of them */
	char		key[SIFT_PREFIX_KEY_MAX];
} CacheKey;

typedef struct CacheEnt
{
	CacheKey	key;			/* first: the hash key */
	SiftTermInfo info;
	uint8	   *blob;			/* with its padding; NULL for an inline term */
	uint8		left_out;		/* the largest bound among the terms the union left out */
	uint64		nterms;			/* dictionary terms matched by the leaf in this segment */
	Size		size;
	uint64		used;			/* sift_cache_tick() of its last use */
	bool		stale;
	int			pins;			/* a pinned entry is out of the eviction list */
	struct CacheEnt *newer;		/* the entries by use: the list ends are the newest and the oldest */
	struct CacheEnt *older;
} CacheEnt;

static HTAB *cache;
static MemoryContext cache_cx;
static CacheEnt *cache_newest;
static CacheEnt *cache_lru;

static void
cache_key(const SiftSegment *seg, const char *key, int keylen, bool scoring, int min_bound,
		  uint32 sb_lo, uint32 sb_hi, CacheKey *k)
{
	uint64		sum_dl;

	memset(k, 0, sizeof(CacheKey));
	k->rel = seg->index->rd_locator;
	k->gen = seg->entry.gen;
	k->header_blk = seg->entry.header_blk;
	sift_seg_live_totals((SiftSegment *) seg, &k->live_ndocs, &sum_dl);
	k->sb_lo = sb_lo;
	k->sb_hi = sb_hi;
	k->keylen = keylen;
	k->scoring = scoring;
	k->min_bound = (uint8) min_bound;
	memcpy(k->key, key, keylen);
}

static uint8 *
blob_copy(MemoryContext mcxt, const uint8 *blob, const SiftTermInfo *info, int flags)
{
	uint8	   *c;

	if (blob == NULL)
		return NULL;
	c = MemoryContextAllocAligned(mcxt, (Size) info->post_len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, flags);
	if (c != NULL)
		memcpy(c, blob, (Size) info->post_len + SIFT_KERN_PAD);
	return c;
}

static void
cache_unlink(CacheEnt *e)
{
	if (e->newer)
		e->newer->older = e->older;
	else
		cache_newest = e->older;
	if (e->older)
		e->older->newer = e->newer;
	else
		cache_lru = e->newer;
}

static void
cache_link_newest(CacheEnt *e)
{
	e->newer = NULL;
	e->older = cache_newest;
	if (cache_newest)
		cache_newest->newer = e;
	else
		cache_lru = e;
	cache_newest = e;
	e->used = sift_cache_tick();
}

static uint64
cache_oldest(void *ctx)
{
	(void) ctx;
	return cache_lru ? cache_lru->used : UINT64_MAX;
}

static void
cache_drop(CacheEnt *e)
{
	if (e->pins == 0 && !e->stale)
		cache_unlink(e);
	if (e->blob)
		sift_cache_free(e->blob);
	hash_search(cache, &e->key, HASH_REMOVE, NULL);
}

static bool
cache_evict_one(void *ctx)
{
	(void) ctx;
	if (cache_lru == NULL)
		return false;
	cache_drop(cache_lru);
	return true;
}

static const SiftCacheKind prefix_kind = {"bm25_prefix", cache_oldest, cache_evict_one, NULL};

/* Pinned unions remain valid until the context of the caller is reset. */
void
sift_prefix_drop_file(const RelFileLocator *loc)
{
	HASH_SEQ_STATUS seq;
	CacheEnt   *e;

	sift_host_cache_lock();
	if (cache)
	{
		hash_seq_init(&seq, cache);
		while ((e = hash_seq_search(&seq)) != NULL)
			if (memcmp(&e->key.rel, loc, sizeof(*loc)) == 0)
			{
				if (e->pins > 0)
					e->stale = true;
				else
					cache_drop(e);
			}
	}
	sift_host_cache_unlock();
}

static void
cache_put(const CacheKey *k, const SiftTermInfo *info, const uint8 *blob, uint8 left_out, uint64 nterms)
{
	Size		size = sizeof(CacheEnt) + (blob ? (Size) info->post_len + SIFT_KERN_PAD : 0);
	CacheEnt   *e;
	uint8	   *copy;

	if (cache == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(CacheKey),.entrysize = sizeof(CacheEnt)};

		cache_cx = sift_cache_create_context("sift cache prefix");
		ctl.hcxt = cache_cx;
		cache = hash_create("sift prefix cache", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		sift_cache_register(&prefix_kind);
	}
	if (size > sift_cache_limit_bytes() / 2 || !sift_cache_room(size) || hash_search(cache, k, HASH_FIND, NULL) != NULL)
		return;
	e = hash_search(cache, k, HASH_ENTER, NULL);
	if ((copy = blob_copy(cache_cx, blob, info, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM)) == NULL && blob != NULL)
	{
		hash_search(cache, k, HASH_REMOVE, NULL);
		return;
	}
	e->info = *info;
	e->blob = copy;
	e->left_out = left_out;
	e->nterms = nterms;
	e->size = size;
	e->pins = 0;
	e->stale = false;
	cache_link_newest(e);
	if (!sift_cache_commit())
		cache_drop(e);
}

/*
 * A cached blob answers a scoring request, and the other way round only with its own kind; the union of all the terms answers a request that leaves terms out
 * (it holds them, which the caller's score allows), and a union that leaves terms out answers the request for the same bound only. A full-segment union also
 * answers any narrowed [sb_lo, sb_hi] request. The caller holds the cache lock and pins the entry before it lets go.
 */
static CacheEnt *
cache_find(const SiftSegment *seg, const char *key, int keylen, bool scoring, int min_bound, uint32 sb_lo, uint32 sb_hi)
{
	const SiftSegHeaderData *h = seg->hdr;
	const int	bounds[2] = {0, min_bound};
	const uint32 rlo[2] = {h->sb_lo, sb_lo};
	const uint32 rhi[2] = {h->sb_hi, sb_hi};
	int			nr = (sb_lo != h->sb_lo || sb_hi != h->sb_hi) ? 2 : 1;
	CacheEnt   *e = NULL;
	CacheKey	k;

	if (cache == NULL)
		return NULL;
	for (int r = 0; r < nr && e == NULL; r++)
		for (int b = 0; b < (min_bound > 0 ? 2 : 1) && e == NULL; b++)
			for (int plain = 0; plain <= !scoring && e == NULL; plain++)
			{
				cache_key(seg, key, keylen, !plain, bounds[b], rlo[r], rhi[r], &k);
				e = hash_search(cache, &k, HASH_FIND, NULL);
				if (e && e->stale)
					e = NULL;
			}
	return e;
}

bool
sift_prefix_cache_has(const SiftSegment *seg, const char *key, int keylen, bool scoring,
					  int min_bound, uint32 sb_lo, uint32 sb_hi, int lim)
{
	const SiftSegHeaderData *h = seg->hdr;
	CacheEnt   *e;
	bool		found;

	if (key == NULL || keylen <= 0 || keylen > SIFT_PREFIX_KEY_MAX || sift_cache_limit_bytes() == 0)
		return false;
	sb_lo = Max(sb_lo, h->sb_lo);
	sb_hi = Min(sb_hi, h->sb_hi);
	if (sb_lo > sb_hi)
		return false;
	sift_host_cache_lock();
	e = cache_find(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi);
	found = e != NULL && e->nterms > (uint64) lim;
	sift_host_cache_unlock();
	return found;
}

static void
cache_unpin(void *arg)
{
	CacheEnt   *e = arg;

	sift_host_cache_lock();
	if (--e->pins == 0)
	{
		if (e->stale)
			cache_drop(e);
		else
			cache_link_newest(e);
	}
	sift_host_cache_unlock();
}

/*
 * The cache is one for all the threads of a host that has them (sift_host_cache_lock: no lock in PostgreSQL, where a backend is alone): its table, lists and
 * copies are touched under the lock, the build of a union never is, so queries for different prefixes build at once.
 */
const uint8 *
sift_prefix_union(SiftSegment *seg, SiftTermMatcher *m, const char *key, int keylen, const SiftScoreRef *ref,
				  bool scoring, int min_bound, uint32 sb_lo, uint32 sb_hi, MemoryContext mcxt,
				  SiftTermInfo *info, uint8 *left_out, bool *pinned)
{
	const SiftSegHeaderData *h = seg->hdr;
	bool		cached = key != NULL && keylen <= SIFT_PREFIX_KEY_MAX && sift_cache_limit_bytes() > 0;
	const uint8 *blob;
	uint8		left = 0;
	uint64		nterms = 0;

	*pinned = false;
	sb_lo = Max(sb_lo, h->sb_lo);
	sb_hi = Min(sb_hi, h->sb_hi);
	if (sb_lo > sb_hi)
	{
		memset(info, 0, sizeof(SiftTermInfo));
		info->slot = -1;
		if (left_out)
			*left_out = 0;
		return NULL;
	}
	if (cached)
	{
		CacheEnt   *e;
		MemoryContextCallback *pin = MemoryContextAlloc(mcxt, sizeof(*pin));

		sift_host_cache_lock();
		e = cache_find(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi);
		if (e)
		{
			*info = e->info;
			if (left_out)
				*left_out = e->left_out;
			if (e->pins++ == 0)
				cache_unlink(e);
			sift_host_cache_unlock();
			*pin = (MemoryContextCallback) {.func = cache_unpin,.arg = e};
			MemoryContextRegisterResetCallback(mcxt, pin);
			*pinned = true;
			return e->blob;
		}
		sift_host_cache_unlock();
		pfree(pin);
	}
	blob = union_build(seg, m, ref, scoring, min_bound, sb_lo, sb_hi, mcxt, info, &left, &nterms);
	if (cached)
	{
		CacheKey	k;

		cache_key(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi, &k);
		sift_host_cache_lock();
		cache_put(&k, info, blob, left, nterms);
		sift_host_cache_unlock();
	}
	if (left_out)
		*left_out = left;
	return blob;
}
