/*
 * bm25/livebounds.c - persisted dirty-block WAND upper-bound overrides in live2.
 *
 * When VACUUM marks docs dead in a segment's live2 run without rewriting the
 * segment (below dead_rewrite_pct), on-disk posting block bounds stay at the
 * build-time maxima. Refreshing the bounded override sidecar in live2 over
 * live2's all-snapshot-dead liveness bitmaps lets fresh backends skip cold
 * blocks immediately while remaining 100% MVCC-safe.
 */

#include "bm25/kernels/kernels.h"
#include "core/cmp.h"
#include "core/f1/live/live.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"

static inline int
bound_entry_cmp(const void *a, const void *b)
{
	const SiftLive2BoundEntry *ea = a;
	const SiftLive2BoundEntry *eb = b;

	if (ea->post_off != eb->post_off)
		return ea->post_off < eb->post_off ? -1 : 1;
	if (ea->sb != eb->sb)
		return ea->sb < eb->sb ? -1 : 1;
	return 0;
}

bool
sift_seg_has_live_bounds(SiftSegment *seg)
{
	Live2	   *l2;

	if (seg->fmt < SIFT_SEGFMT_LIVEROWS || !(seg->entry.flags & SIFT_SEG_DIRTY))
		return false;
	l2 = live2(seg);
	if (!l2->bounds_loaded)
	{
		SiftLive	l = seg_live(seg);

		l2->nbounds = sift_live2_bounds_read(&l, &l2->h, &l2->bounds, seg->mcxt);
		l2->bounds_loaded = true;
	}
	return l2->nbounds > 0;
}

bool
sift_seg_apply_live_bounds(SiftSegment *seg, uint64 post_off, uint32 sb,
						   const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB])
{
	Live2	   *l2;
	uint32		lo,
				hi;

	if (!sift_seg_has_live_bounds(seg))
		return false;
	l2 = live2(seg);
	lo = 0;
	hi = l2->nbounds;
	SIFT_BISECT(uint32, mid, lo, hi,
				l2->bounds[mid].post_off < post_off ||
				(l2->bounds[mid].post_off == post_off && l2->bounds[mid].sb < sb));
	if (lo >= l2->nbounds || l2->bounds[lo].post_off != post_off || l2->bounds[lo].sb != sb)
		return false;
	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		out[b] = Min(disk[b], l2->bounds[lo].blk[b]);
	return true;
}

typedef struct DirtySB
{
	uint32		sb;
	uint32		dirty_blks;		/* bit b set when block b has >= 1 dead doc */
} DirtySB;

typedef struct BoundCand
{
	SiftLive2BoundEntry ent;
	uint64		score;			/* df * sum_b(disk[b] - eff[b]) for capacity eviction */
} BoundCand;

typedef struct BoundScan
{
	SiftSegment *seg;
	SiftScoreRef ref;
	int			nfields;
	MemoryContext cx;
	MemoryContext termcx;
	DirtySB    *dirty;
	uint32		ndirty;
	BoundCand  *cand;
	uint32		ncand;
	uint32		max_cand;
	uint8	   *blk_tf;
	uint32		tfcap;
	uint16		zero[SIFT_OFFMASK_WORDS * 64];
} BoundScan;

static int
cand_score_cmp(const void *a, const void *b)
{
	const BoundCand *ca = a;
	const BoundCand *cb = b;

	if (ca->score != cb->score)
		return ca->score > cb->score ? -1 : 1;
	return bound_entry_cmp(&ca->ent, &cb->ent);
}

static void
cand_push(BoundScan *bs, const BoundCand *c)
{
	if (bs->max_cand == 0)
		return;
	if (bs->ncand < bs->max_cand)
	{
		uint32		pos;

		if (bs->cand == NULL)
			bs->cand = MemoryContextAlloc(bs->cx, (Size) bs->max_cand * sizeof(BoundCand));
		pos = bs->ncand++;
		while (pos > 0)
		{
			uint32		parent = (pos - 1) >> 1;

			if (cand_score_cmp(c, &bs->cand[parent]) <= 0)
				break;
			bs->cand[pos] = bs->cand[parent];
			pos = parent;
		}
		bs->cand[pos] = *c;
		return;
	}
	if (cand_score_cmp(&bs->cand[0], c) <= 0)
		return;
	{
		uint32		pos = 0;

		while (pos * 2 + 1 < bs->ncand)
		{
			uint32		left = pos * 2 + 1;
			uint32		worst = pos;

			if (cand_score_cmp(&bs->cand[left], c) > 0)
				worst = left;
			if (left + 1 < bs->ncand &&
				cand_score_cmp(&bs->cand[left + 1], worst == pos ? c : &bs->cand[worst]) > 0)
				worst = left + 1;
			if (worst == pos)
				break;
			bs->cand[pos] = bs->cand[worst];
			pos = worst;
		}
		bs->cand[pos] = *c;
	}
}

static inline uint64
row_any_words(const uint64 row[SIFT_OFFMASK_WORDS])
{
	uint64		has = 0;

	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		has |= row[k];
	return has;
}

static bool
grp_block_mask(const sift_grp *g, int b, uint64 tm[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS])
{
	int			wd = (b * SIFT_BLK_PAGES) / 64,
				sh = (b * SIFT_BLK_PAGES) % 64;
	uint64		bmask = (UINT64CONST(1) << SIFT_BLK_PAGES) - 1;
	uint32		pm = (uint32) ((g->pages[wd] >> sh) & bmask),
				idx = 0;

	if (pm == 0)
		return false;
	for (int j = 0; j < wd; j++)
		idx += pg_popcount64(g->pages[j]);
	idx += pg_popcount64(g->pages[wd] & ((UINT64CONST(1) << sh) - 1));
	memset(tm, 0, sizeof(uint64) * SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS);
	for (; pm; pm &= pm - 1, idx++)
	{
		int			pg = pg_rightmost_one_pos32(pm);

		memcpy(tm[pg], g->off + (size_t) idx * g->w, g->w);
	}
	return true;
}

static void
grp_block_bases(const sift_grp *g, uint32 base[SIFT_BLKS_PER_SB + 1])
{
	const uint8 *off = g->off;
	uint32		n = 0;
	uint64		bmask = (UINT64CONST(1) << SIFT_BLK_PAGES) - 1;

	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
	{
		int			wd = (b * SIFT_BLK_PAGES) / 64,
					sh = (b * SIFT_BLK_PAGES) % 64;
		size_t		len = (size_t) pg_popcount64((g->pages[wd] >> sh) & bmask) * g->w;

		base[b] = n;
		n += sift_popcount(off, len);
		off += len;
	}
	base[SIFT_BLKS_PER_SB] = n;
}

static uint8
tighten_block(BoundScan *bs, SiftPostingCursor *pc, const sift_grp *g, const SiftDocChunk *dc,
			  const SiftBm25 *bm, int field, int b, uint8 cur_bound,
			  bool *based, bool *all_tf1, uint32 base[SIFT_BLKS_PER_SB + 1])
{
	uint64		tm[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
	uint64		tmc[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
	const uint16 *dl[SIFT_BLK_PAGES];
	uint32		live_pages = 0,
				rank = 0;
	const uint8 *tf = NULL;
	uint8		max_q = 0;

	if (!grp_block_mask(g, b, tm))
		return 0;
	memcpy(tmc, tm, sizeof(tmc));
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		if (row_any_words(tmc[pg]) &&
			sift_seg_page_mask_live(bs->seg, dc, b * SIFT_BLK_PAGES + pg, tmc[pg]))
			live_pages |= 1u << pg;
	}
	if (memcmp(tm, tmc, sizeof(tm)) == 0)
		return cur_bound;
	if (live_pages == 0)
		return 0;
	if (!*based)
	{
		*all_tf1 = sift_post_group_all_tf1(pc);
		if (!*all_tf1)
			grp_block_bases(g, base);
		*based = true;
	}
	if (!*all_tf1)
	{
		uint32		cnt = base[b + 1] - base[b];

		if (cnt + SIFT_KERN_PAD > bs->tfcap)
		{
			bs->tfcap = Max(cnt + SIFT_KERN_PAD, bs->tfcap ? bs->tfcap * 2 : 1024);
			SIFT_REGROW_IN(bs->cx, bs->blk_tf, bs->tfcap);
		}
		sift_post_block_tf(pc, base[b], cnt, bs->blk_tf);
		tf = bs->blk_tf;
	}
	if (field >= 0)
		sift_seg_block_field_dl(bs->seg, dc, b, live_pages, field, dl);
	else
		sift_seg_block_dl(bs->seg, dc, b, live_pages, dl);
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		const uint16 *drow = dl[pg] ? dl[pg] : bs->zero;

		max_q = sift_bm25_row_max_bound(bm, tm[pg], tmc[pg], tf, drow, max_q, cur_bound, &rank);
		if (max_q >= cur_bound)
			return cur_bound;
	}
	return max_q;
}

static bool
lookup_disk_bounds(SiftPostingCursor *pc, const SiftGroupBounds *gb, int ngb,
				   uint32 gid, uint32 *wpos, uint8 out[SIFT_BLKS_PER_SB])
{
	if (gb != NULL)
	{
		int			lo = 0,
					hi = ngb;

		SIFT_BISECT(int, mid, lo, hi, gb[mid].gid < gid);
		if (lo >= ngb || gb[lo].gid != gid)
			return false;
		memcpy(out, gb[lo].blk_bound, SIFT_BLKS_PER_SB);
		return true;
	}
	*wpos = sift_post_window_seek(pc, *wpos, gid);
	if (*wpos < (uint32) ngb)
	{
		const SiftGroupBounds *wb = sift_post_window_bound(pc, *wpos);

		if (wb->gid == gid)
		{
			memcpy(out, wb->blk_bound, SIFT_BLKS_PER_SB);
			return true;
		}
	}
	return false;
}

static bool
bound_term_cb(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	BoundScan  *bs = arg;
	SiftSegment *seg = bs->seg;
	SiftPostingCursor *pc;
	sift_cur   *cur;
	const SiftGroupBounds *gb;
	int			ngb,
				field;
	uint32		i = 0,
				wpos = 0;
	SiftBm25	bm;

	if ((info->flags & SIFT_TERM_INLINE) != 0 || info->df == 0)
		return true;
	field = (len > 0 && SIFT_FIELD_TERM(term[0], bs->nfields)) ? ((unsigned char) term[0] - SIFT_FIELD_BASE) : -1;
	bm = (SiftBm25) {
		.k1 = bs->ref.k1,
		.b = bs->ref.b,
		.avgdl = field >= 0 ? sift_seg_field_avgdl_ref(seg, field) : seg->hdr->avgdl_ref
	};
	if (bm.avgdl <= 0.0f)
		bm.avgdl = 1.0f;
	pc = sift_seg_post_open(seg, info, bs->termcx);
	gb = sift_post_bounds(pc, &ngb);
	cur = sift_post_cursor(pc);
	while (i < bs->ndirty)
	{
		const DirtySB *d = &bs->dirty[i];
		uint32		pg = sift_cur_peek_gid(cur, d->sb);

		if (pg == UINT32_MAX)
			break;
		if (pg == d->sb)
		{
			uint8		disk[SIFT_BLKS_PER_SB];
			uint8		eff[SIFT_BLKS_PER_SB];
			const sift_grp *g;
			SiftDocChunk dc;
			bool		based = false,
						all_tf1 = false,
						changed = false;
			uint32		base[SIFT_BLKS_PER_SB + 1];
			uint32		drop = 0;

			if (!lookup_disk_bounds(pc, gb, ngb, pg, &wpos, disk))
			{
				i++;
				continue;
			}
			memcpy(eff, disk, sizeof(eff));
			g = sift_seek(cur, pg);
			sift_sr_unlock(&seg->sr);
			if (g != NULL && sift_seg_docs(seg, pg, &dc))
			{
				for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
				{
					uint8		nb;

					if (!(d->dirty_blks & (1u << b)) || eff[b] == 0)
						continue;
					nb = tighten_block(bs, pc, g, &dc, &bm, field, b, eff[b], &based, &all_tf1, base);
					if (nb < eff[b])
					{
						drop += eff[b] - nb;
						eff[b] = nb;
						changed = true;
					}
				}
			}
			if (changed)
			{
				BoundCand	c = {
					.ent = {.post_off = info->post_off,.sb = pg,.pad = 0},
					.score = (uint64) info->df * drop
				};

				memcpy(c.ent.blk, eff, SIFT_BLKS_PER_SB);
				cand_push(bs, &c);
			}
			i++;
		}
		else
		{
			uint32		hi = bs->ndirty;

			i++;
			SIFT_BISECT(uint32, mid, i, hi, bs->dirty[mid].sb < pg);
		}
	}
	sift_sr_release(&seg->sr);
	MemoryContextReset(bs->termcx);
	CHECK_FOR_INTERRUPTS();
	return true;
}

static uint32
sb_dirty_blocks(SiftSegment *seg, DocMap *dm, int64 i)
{
	uint32		sb = docref(seg, dm, i).sb,
				dirty_blks = 0;
	const sift_grp *rows;
	int			k = 0;

	load_sb(seg, dm, i);
	index_sb(seg, dm);
	rows = live2_rows(seg, sb);
	if (rows == NULL || memcmp(rows->pages, dm->pagemask, sizeof(dm->pagemask)) != 0)
		corrupt(seg, "The live rows of SB %u are not those of its pages.", sb);
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		const uint64 *om,
				   *live;

		if (!dm->ix->rows[p])
			continue;
		om = dm->om + dm->ix->maskidx[p] * SIFT_OFFMASK_WORDS;
		live = (const uint64 *) (rows->off + (Size) k * rows->w);
		for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
		{
			uint64		lv = wd < (int) (rows->w / 8) ? live[wd] : 0;

			if (om[wd] & ~lv)
			{
				dirty_blks |= 1u << (p >> SIFT_BLK_SHIFT);
				break;
			}
		}
		k++;
	}
	return dirty_blks;
}

void
sift_seg_refresh_bounds(SiftSegment *seg, const SiftScoreRef *ref)
{
	SiftLive	l = seg_live(seg);
	SiftLive2HeaderData h;
	SiftLive2BoundsHdr bh;
	DocMap	   *dm;
	MemoryContext cx;
	BoundScan	bs = {0};
	uint8		dirty_buf[BLCKSZ];
	uint32		dirty_page = UINT32_MAX,
				dcap = 0,
				nout;
	SiftLive2BoundEntry *entries = NULL;

	if (seg->fmt < SIFT_SEGFMT_LIVEROWS)
		return;
	sift_live2_header(&l, &h);
	if (!sift_live2_bounds_header(&l, &h, &bh) || bh.ndead == h.ndead)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift live bounds refresh");
	bs.seg = seg;
	bs.ref = ref ? *ref : (SiftScoreRef) {1.2f, 0.75f, 0};
	bs.nfields = sift_seg_nfields(seg);
	bs.cx = cx;
	bs.max_cand = Min(bh.cap, (uint32) SIFT_LIVE2_BOUNDS_MAX);
	bs.termcx = sift_mem_allocset_create(cx, "sift live bounds term");
	dm = docmap(seg);
	live2(seg)->rok = false;
	for (int64 i = 0; i < dm->nsb; i++)
	{
		uint32		sb = docref(seg, dm, i).sb,
					byte = (sb - seg->hdr->sb_lo) / 8,
					base = byte / BLCKSZ * BLCKSZ,
					dblks;

		if (base != dirty_page)
		{
			sift_live_copy(&l, sift_live2_dirty_start(&h) + base,
						   Min(sizeof(dirty_buf), (h.nsb + 7) / 8 - base), dirty_buf);
			dirty_page = base;
		}
		if (!(dirty_buf[byte - base] & (1 << ((sb - seg->hdr->sb_lo) % 8))))
			continue;
		dblks = sb_dirty_blocks(seg, dm, i);
		if (dblks == 0)
			continue;
		if (bs.ndirty == dcap)
		{
			dcap = Max(16, dcap * 2);
			SIFT_REGROW_IN(cx, bs.dirty, (Size) dcap * sizeof(DirtySB));
		}
		bs.dirty[bs.ndirty++] = (DirtySB) {.sb = sb,.dirty_blks = dblks};
		sift_sr_release(&seg->sr);
		CHECK_FOR_INTERRUPTS();
	}
	if (bs.ndirty > 0)
		sift_dict_scan(seg->dict, NULL, 0, NULL, 0, bound_term_cb, &bs);
	nout = bs.ncand;
	if (nout > 0)
	{
		entries = MemoryContextAlloc(cx, (Size) nout * sizeof(SiftLive2BoundEntry));
		for (uint32 i = 0; i < nout; i++)
			entries[i] = bs.cand[i].ent;
		qsort(entries, nout, sizeof(SiftLive2BoundEntry), bound_entry_cmp);
	}
	sift_live2_set_bounds(&l, &h, entries, nout, h.ndead);
	live2(seg)->bounds_loaded = false;
	live2(seg)->rok = false;
	sift_sr_release(&seg->sr);
	MemoryContextDelete(cx);
}
