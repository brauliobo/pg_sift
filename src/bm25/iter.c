/*
 * bm25/iter.c - the cursor tree of a bound plan per segment and the iterator over its matches in heap order.
 */
#include "core/host.h"

#include <math.h>

#include "bm25/eval/eval.h"
#include "bm25/eval/int.h"
#include "bm25/segment/segment.h"

/* AND / OR of k >= 1 cursors; the single cursor itself for k = 1 */
static sift_cur *
op_cursor(SegCurs *cs, MemoryContext cx, EvalKind kind, sift_cur **kid, int k)
{
	sift_cur   *c;

	if (k == 1)
		return kid[0];
	c = MemoryContextAllocZero(cx, sizeof(sift_cur));
	if (kind == EN_AND)
		sift_cur_and(c, kid, k, cursor_buf(cx));
	else
	{
		sift_cur_or(c, kid, k, cursor_buf(cx));
		if (k > SIFT_OR_HEAP_MIN)
			sift_cur_or_heap(c, MemoryContextAlloc(cx, k * sizeof(sift_cur *)));
	}
	if (cs)
		cs->ops = lappend(cs->ops, c);
	return c;
}

static sift_cur *
leaf_cursor(SiftPlan *p, int s, const EvalLeaf *l, SegCurs *cs, const IterCurs *ic, MemoryContext cx)
{
	sift_cur  **kid = MemoryContextAlloc(cx, Max(l->nterms[s], 1) * sizeof(sift_cur *));
	SiftPostingCursor **pc = MemoryContextAlloc(cx, Max(l->nterms[s], 1) * sizeof(SiftPostingCursor *));
	bool		narrowed = cs && cs->leafor && l->scoring && l->nterms[s] > 1;
	sift_cur   *orc = NULL;

	for (int i = 0; i < l->nterms[s]; i++)
	{
		const LeafTerm *t = &l->terms[s][i];

		pc[i] = t->blob ? sift_post_open_blob(&t->info, t->blob, cx) : sift_post_open(&p->seg[s]->sr, &t->info, cx);
		kid[i] = sift_post_cursor(pc[i]);
		if (cs && !narrowed)
			cs->posting = lappend(cs->posting, pc[i]);
	}
	if (l->nterms[s] > 0)
		orc = op_cursor(cs, cx, EN_OR, kid, l->nterms[s]);
	if (cs && cs->leafpc)
		cs->leafpc[l - p->leaves] = pc;
	else if (ic)
		ic->leafpc[l - p->leaves] = pc;
	if (narrowed)
		cs->leafor[l - p->leaves] = orc;
	return orc;
}

/* kid[0] AND NOT kid[1] */
static sift_cur *
andnot_cursor(SegCurs *cs, MemoryContext cx, sift_cur *keep, sift_cur *drop)
{
	sift_cur  **kid = MemoryContextAlloc(cx, 2 * sizeof(sift_cur *));
	sift_cur   *an = MemoryContextAllocZero(cx, sizeof(sift_cur));

	kid[0] = keep;
	kid[1] = drop;
	sift_cur_andnot(an, kid, cursor_buf(cx));
	if (cs)
		cs->ops = lappend(cs->ops, an);
	return an;
}

/* Every live doc of the segment; an operator cursor of the ranker, which starts each superblock again */
static sift_cur *
all_cursor(SiftPlan *p, int s, SegCurs *cs, MemoryContext cx)
{
	sift_cur   *c = sift_seg_live_cursor(p->seg[s], cx);

	if (cs)
		cs->ops = lappend(cs->ops, c);
	return c;
}

static sift_cur *
make_phrase_cursor(SiftPlan *p, int s, int ph, sift_cur *kid, SegCurs *cs, const IterCurs *ic, MemoryContext cx)
{
	sift_cur   *c = phrase_cursor(p, s, ph, kid, ic, cx);

	if (cs && c && c != kid)
		cs->ops = lappend(cs->ops, c);
	return c;
}

/* Cursor over the segment's matches of n, NULL when there are none; without cs, ic keeps every leaf's cursors */
sift_cur *
seg_cursor(SiftPlan *p, int s, const EvalNode *n, SegCurs *cs, const IterCurs *ic, MemoryContext cx)
{
	sift_cur  **pos,
			  **neg,
			   *c;
	int			npos = 0,
				nneg = 0;
	bool		dead = false,
				required = false;

	check_stack_depth();
	if (n->kind == EN_NOTHING)
		return NULL;
	if (n->kind == EN_ALL)
		return all_cursor(p, s, cs, cx);
	if (n->kind == EN_NOT)
	{
		c = seg_cursor(p, s, n->child[0], cs, ic, cx);
		return c ? andnot_cursor(cs, cx, all_cursor(p, s, cs, cx), c) : all_cursor(p, s, cs, cx);
	}
	if (n->kind == EN_LEAF)
		return n->phrase < 0 ? leaf_cursor(p, s, &p->leaves[n->leaf], cs, ic, cx) :
			make_phrase_cursor(p, s, n->phrase, leaf_cursor(p, s, &p->leaves[n->leaf], cs, ic, cx), cs, ic, cx);
	pos = MemoryContextAlloc(cx, (n->nchild + 1) * sizeof(sift_cur *));
	neg = MemoryContextAlloc(cx, n->nchild * sizeof(sift_cur *));
	for (int i = 0; i < n->nchild; i++)
	{
		const EvalNode *k = n->child[i];
		bool		isnot = k->kind == EN_NOT && n->kind == EN_AND;

		required |= n->kind == EN_AND && !isnot;
		c = seg_cursor(p, s, isnot ? k->child[0] : k, cs, ic, cx);
		if (c == NULL && n->kind == EN_AND && !isnot)
		{
			/* the ranker needs every leaf's cursors, even those of a branch that cannot match */
			if (cs == NULL)
				return NULL;
			dead = true;
		}
		if (c != NULL)
			(isnot ? neg : pos)[isnot ? nneg++ : npos++] = c;
	}
	if (n->kind == EN_AND && !required && !dead)
		pos[npos++] = all_cursor(p, s, cs, cx);
	if (npos == 0 || dead)
		return NULL;
	c = op_cursor(cs, cx, n->kind, pos, npos);
	if (n->phrase >= 0)
		c = make_phrase_cursor(p, s, n->phrase, c, cs, ic, cx);
	if (nneg > 0)
		c = andnot_cursor(cs, cx, c, op_cursor(cs, cx, EN_OR, neg, nneg));
	return c;
}

sift_cur *
seg_rank_cursor(SiftPlan *p, int s, SegCurs *cs, const IterCurs *ic, MemoryContext cx)
{
	sift_cur   *root = seg_cursor(p, s, p->root, cs, ic, cx);
	SegCurs		guard = {.ops = cs->ops,.posting = cs->posting};
	sift_cur  **kids;

	if (root == NULL || p->score_root == NULL)
		return root;
	kids = MemoryContextAlloc(cx, 2 * sizeof(sift_cur *));
	kids[0] = root;
	kids[1] = seg_cursor(p, s, p->score_root, &guard, NULL, cx);
	cs->ops = guard.ops;
	cs->posting = guard.posting;
	return kids[1] ? op_cursor(cs, cx, EN_AND, kids, 2) : NULL;
}

static sift_cur *
iter_cursor(SiftPlan *p, int s, const IterCurs *ic, bool zero)
{
	sift_cur   *root = seg_cursor(p, s, p->root, NULL, ic, p->mcxt);
	sift_cur   *scored;

	if (root == NULL || !zero)
		return root;
	scored = seg_cursor(p, s, p->score_root, NULL, NULL, p->mcxt);
	return scored ? andnot_cursor(NULL, p->mcxt, root, scored) : root;
}

static SiftMatchIter *
iter_begin(SiftPlan *plan, bool zero)
{
	SiftMatchIter *it = MemoryContextAllocZero(plan->mcxt, sizeof(SiftMatchIter));

	sift_plan_widen(plan, -INFINITY);
	it->plan = plan;
	it->zero = zero;
	it->root = MemoryContextAllocZero(plan->mcxt, Max(plan->nsegs, 1) * sizeof(sift_cur *));
	it->grp = MemoryContextAllocZero(plan->mcxt, Max(plan->nsegs, 1) * sizeof(sift_grp *));
	it->om = MemoryContextAllocAligned(plan->mcxt, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64),
									   SIFT_SIMD_ALIGN, 0);
	if (plan->nattrs)
		it->aom = MemoryContextAlloc(plan->mcxt, SIFT_SB_PAGES * sizeof(*it->aom));
	it->page = SIFT_SB_PAGES;
	it->sb_end = UINT32_MAX;
	if (plan->nphr > 0)
	{
		it->pos = posctx_create(plan);
		it->curs = MemoryContextAllocZero(plan->mcxt, Max(plan->nsegs, 1) * sizeof(IterCurs));
	}
	if (plan->heap)
	{
		it->som = MemoryContextAllocAligned(plan->mcxt, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64),
											SIFT_SIMD_ALIGN, 0);
		it->sure = MemoryContextAllocZero(plan->mcxt, Max(plan->nsegs, 1) * sizeof(sift_cur *));
	}
	sift_plan_prefetch_blobs(plan);
	for (int s = 0; s < plan->nsegs; s++)
	{
		if (it->curs)
		{
			it->curs[s].leafpc = MemoryContextAllocZero(plan->mcxt, Max(plan->nleaves, 1) * sizeof(SiftPostingCursor **));
			it->curs[s].pos = it->pos;
		}
		it->root[s] = iter_cursor(plan, s, it->curs ? &it->curs[s] : NULL, zero);
		if (it->sure && plan->sure && plan->segheap[s])
			it->sure[s] = seg_cursor(plan, s, plan->sure, NULL, NULL, plan->mcxt);
		sift_sr_release(&plan->seg[s]->sr);
	}
	return it;
}

SiftMatchIter *
sift_iter_begin(SiftPlan *plan)
{
	return iter_begin(plan, false);
}

SiftMatchIter *
sift_iter_zero(SiftPlan *plan)
{
	return iter_begin(plan, true);
}

void
sift_iter_ranges(SiftMatchIter *it, SiftNextRangeFn next, void *arg)
{
	it->next_range = next;
	it->range_arg = arg;
	it->sb_end = it->next_sb;
}

void
sift_iter_end(SiftMatchIter *it)
{
	for (int s = 0; s < it->plan->nsegs; s++)
		sift_sr_release(&it->plan->seg[s]->sr);
}

/* Points the phrase walkers at the groups the tree's cursors hold in SB gid: every term of a match is there */
static void
iter_phrase_groups(SiftMatchIter *it, int s, uint32 gid)
{
	const SiftPlan *p = it->plan;

	for (int k = 0; k < p->npleaf; k++)
	{
		SiftPostingCursor *pc = it->curs[s].leafpc[p->pleaf[k]][0];
		const sift_cur *c = sift_post_cursor(pc);

		SIFT_INVARIANT(c->state == 1 && c->g.gid == gid, "sift: a phrase term is not positioned at superblock %u", gid);
		posctx_group(it->pos, p->pleaf[k], pc, &c->g);
	}
}

/* Clears the docs of mask that lack a phrase the positions decide */
static void
phrases_filter(PosCtx *c, int s, int page, uint64 *mask)
{
	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		for (uint64 m = mask[k]; m; m &= m - 1)
			if (!phrases_hold(c, s, page, k * 64 + pg_rightmost_one_pos64(m)))
				mask[k] &= ~(m & -m);
}

/* ORs the offsets of mask into a page of an SB buffer (pages, om) */
static void
mask_or(uint64 *pages, uint64 (*om)[SIFT_OFFMASK_WORDS], int page, const uint64 *mask)
{
	if (!(pages[page / 64] & (UINT64CONST(1) << (page & 63))))
	{
		memset(om[page], 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
		pages[page / 64] |= UINT64CONST(1) << (page & 63);
	}
	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		om[page][k] |= mask[k];
}

/* The filter's superblock of the match the iterator found (NULL without a filter) */
const SiftFilterSB *
iter_filter_sb(const SiftMatchIter *it)
{
	return it->plan->filter ? &it->plan->filter->sb[it->flt_pos] : NULL;
}

/* Keeps of mask what the filter keeps of the page: false when it keeps none of the page (an exact page ANDs its offsets in) */
bool
filter_page_mask(const SiftFilter *f, const SiftFilterSB *fs, int page, uint64 *mask)
{
	int			wd = page / 64,
				row = 0;

	if (!(fs->pages[wd] >> (page & 63) & 1))
		return false;
	if (fs->lossy[wd] >> (page & 63) & 1)
		return true;
	for (int w = 0; w < wd; w++)
		row += pg_popcount64(fs->pages[w] & ~fs->lossy[w]);
	row += pg_popcount64(fs->pages[wd] & ~fs->lossy[wd] & ((UINT64CONST(1) << (page & 63)) - 1));
	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		mask[k] &= f->row[fs->row + row][k];
	return true;
}

typedef struct IterBridgeMask
{
	const SiftTidBridge *bridge;
	const SiftTidBridgeSB *sb;
	int			block;
	uint64		offsets[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
} IterBridgeMask;

static void
bridge_page_mask(IterBridgeMask *b, int page, uint64 *mask)
{
	int			block = page / SIFT_BLK_PAGES,
				in_block = page % SIFT_BLK_PAGES;

	if (b->block != block)
	{
		b->block = block;
		sift_tidbridge_block_mask(b->bridge, b->sb, block, b->offsets, NULL);
	}
	for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
		mask[w] &= b->offsets[in_block][w];
}

/*
 * ORs the live part of one segment's group into the SB buffer, minus the docs the positions refute. The sure
 * group (the sure tree's) goes to the buffer of the matches that need no recheck instead. So do the matches
 * of a segment whose positions decide every phrase.
 */
static void
iter_merge(SiftMatchIter *it, int s, const sift_grp *g, bool sure, IterBridgeMask *bridge)
{
	const SiftPlan *p = it->plan;
	SiftSegment *seg = p->seg[s];
	const uint8 *off = g->off;
	bool		dirty = (seg->entry.flags & SIFT_SEG_DIRTY) && sift_seg_sb_dirty(seg, g->gid);
	bool		pos = !sure && p->npleaf > 0,
				decided = !sure && it->som && (p->segheap == NULL || !p->segheap[s]);
	const SiftFilterSB *fs = iter_filter_sb(it);
	SiftDocChunk dc;
	SiftAttrBlock attr[SIFT_ATTR_MAXCOLS];
	int			ncols = p->nattrs ? sift_seg_attr_ncols(seg) : 0,
				block = -1;

	if (ncols)
	{
		if (sift_seg_attr_excludes(seg, g->gid, p->attrs, p->nattrs))
		{
			sift_sr_release(&seg->sr);
			return;
		}
		sift_seg_docs(seg, g->gid, &dc);
	}
	if (pos)
		iter_phrase_groups(it, s, g->gid);

	for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
	{
		uint64		pages = g->pages[wd],
					selected = bridge ? pages & bridge->sb->page_mask[wd] : pages;
		const uint8 *page_data = off;

		for (uint64 m = selected; m; m &= m - 1, page_data += g->w)
		{
			int			bit = pg_rightmost_one_pos64(m),
						page = wd * 64 + bit;
			uint64		mask[SIFT_OFFMASK_WORDS] = {0},
						unknown[SIFT_OFFMASK_WORDS] = {0};
			bool		any = false;

			if (bridge)
				page_data = off + pg_popcount64(pages & ((UINT64CONST(1) << bit) - 1)) * g->w;
			memcpy(mask, page_data, g->w);
			if (bridge)
				bridge_page_mask(bridge, page, mask);
			if (fs && !filter_page_mask(p->filter, fs, page, mask))
				continue;
			if (dirty)
				sift_seg_live_mask(seg, g->gid, page, mask);
			if (ncols)
			{
				int			b = page / SIFT_BLK_PAGES;

				if (b != block)
				{
					for (int t = 0; t < p->nattrs; t++)
					{
						int			col = p->attrs[t].col;

						if (col < ncols)
							sift_seg_block_attr(seg, &dc, b, UINT32_MAX, col, &attr[col]);
					}
					block = b;
				}

			}
			for (int t = 0; t < p->nattrs; t++)
				sift_seg_attr_page_mask(p->attrs[t].col < ncols ? &attr[p->attrs[t].col] : NULL,
										page % SIFT_BLK_PAGES, &p->attrs[t], mask, unknown);
			if (pos)
				phrases_filter(it->pos, s, page, mask);
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				any |= mask[k] != 0;
			if (!any)
				continue;
			if (sure)
			{
				mask_or(it->spages, it->som, page, mask);
				continue;
			}
			if (p->nphr > 0 && p->segheap[s])
				it->heap[wd] |= UINT64CONST(1) << (page & 63);
			mask_or(it->pages, it->om, page, mask);
			if (decided)
				mask_or(it->spages, it->som, page, mask);
			if (it->aom)
			{
				for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
					mask[k] &= ~unknown[k];
				mask_or(it->apages, it->aom, page, mask);
			}
		}
		off = bridge ? off + pg_popcount64(pages) * g->w : page_data;
	}
	sift_sr_release(&seg->sr);
}

/* Sets the write buffer matches of SB sb in the SB buffer */
static void
iter_merge_wbuf(SiftMatchIter *it, uint32 sb)
{
	const SiftPlan *p = it->plan;

	for (; it->mpos < p->nmhit && sift_block_sb(sift_key_block(p->mhit[it->mpos].key)) == sb; it->mpos++)
	{
		SiftKey		key = p->mhit[it->mpos].key;
		int			page = sift_key_block(key) & (SIFT_SB_PAGES - 1),
					off = (key & 0xFFFF) - 1;

		if ((it->zero && p->mhit[it->mpos].score > 0) ||
			(p->bridge && sift_tidbridge_probe_tid(p->bridge, key, NULL) == SIFT_TIDPROBE_NO))
			continue;
		if (!(it->pages[page / 64] & (UINT64CONST(1) << (page & 63))))
		{
			memset(it->om[page], 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
			it->pages[page / 64] |= UINT64CONST(1) << (page & 63);
		}
		it->om[page][off / 64] |= UINT64CONST(1) << (off & 63);
		if (p->mhit[it->mpos].needs_heap)
			it->heap[page / 64] |= UINT64CONST(1) << (page & 63);
	}
}

/* Continues at superblock sb: the write buffer matches before it are passed */
static void
iter_start_at(SiftMatchIter *it, uint32 sb)
{
	it->next_sb = sb;
	while (it->mpos < it->plan->nmhit && sift_block_sb(sift_key_block(it->plan->mhit[it->mpos].key)) < sb)
		it->mpos++;
}

/* Moves the filter's position to its first superblock at or after sb (a gallop, then a bisection of its last step); false when none is left */
static bool
iter_filter_seek(SiftMatchIter *it, uint32 sb)
{
	const SiftFilter *f = it->plan->filter;
	int64		lo = it->flt_pos,
				step = 1,
				hi;

	if (lo < f->nsb && f->sb[lo].sb < sb)
	{
		while (lo + step < f->nsb && f->sb[lo + step].sb < sb)
		{
			lo += step;
			step <<= 1;
		}
		hi = Min(lo + step, f->nsb);
		lo++;
		SIFT_BISECT(int64, mid, lo, hi, f->sb[mid].sb < sb);
	}
	it->flt_pos = lo;
	return lo < f->nsb;
}

/*
 * Seeks the segments' cursors to the next SB with matches in any of them or in the write buffers
 * (it->grp[s] are their groups there); false at the end. With a filter, only the superblocks it keeps are visited:
 * the segments and the filter take turns seeking to each other's position. A candidate bridge also limits the superblocks visited.
 */
bool
iter_find_sb(SiftMatchIter *it, uint32 *sbp)
{
	for (;;)
	{
		uint32		sb = UINT32_MAX;

		if (it->next_range && it->next_sb >= it->sb_end)
		{
			uint32		lo,
						hi;

			if (!it->next_range(it->range_arg, &lo, &hi))
				return false;
			iter_start_at(it, lo);
			it->sb_end = hi;
		}
		const SiftTidBridge *bridge = it->plan->bridge;

		if (bridge)
		{
			while (it->bridge_pos < bridge->nsbs && bridge->sbs[it->bridge_pos].sb < it->next_sb)
				it->bridge_pos++;
			if (it->bridge_pos == bridge->nsbs)
				return false;
			if (bridge->sbs[it->bridge_pos].sb >= it->sb_end)
			{
				it->next_sb = it->sb_end;
				continue;
			}
			iter_start_at(it, bridge->sbs[it->bridge_pos].sb);
		}
		for (int s = 0; s < it->plan->nsegs; s++)
		{
			it->grp[s] = it->root[s] ? sift_seek(it->root[s], it->next_sb) : NULL;
			if (it->grp[s] && it->grp[s]->gid < sb)
				sb = it->grp[s]->gid;
		}
		if (it->mpos < it->plan->nmhit)
			sb = Min(sb, sift_block_sb(sift_key_block(it->plan->mhit[it->mpos].key)));
		if (sb >= it->sb_end)
		{
			if (!it->next_range)
				return false;
			it->next_sb = it->sb_end;
			continue;
		}
		if (bridge && bridge->sbs[it->bridge_pos].sb != sb)
		{
			it->next_sb = sb;
			continue;
		}
		if (it->plan->filter)
		{
			if (!iter_filter_seek(it, sb))
				return false;
			if (it->plan->filter->sb[it->flt_pos].sb != sb)
			{
				iter_start_at(it, it->plan->filter->sb[it->flt_pos].sb);
				continue;
			}
		}
		CHECK_FOR_INTERRUPTS();
		*sbp = sb;
		return true;
	}
}

/* Loads the next SB with matches in any segment; false at the end */
static bool
iter_load_sb(SiftMatchIter *it)
{
	uint32		sb;

	while (iter_find_sb(it, &sb))
	{
		const SiftTidBridge *bridge = it->plan->bridge;
		IterBridgeMask mask;

		if (bridge)
		{
			mask.bridge = bridge;
			mask.sb = &bridge->sbs[it->bridge_pos];
			mask.block = -1;
		}
		memset(it->pages, 0, sizeof(it->pages));
		memset(it->heap, 0, sizeof(it->heap));
		memset(it->spages, 0, sizeof(it->spages));
		memset(it->apages, 0, sizeof(it->apages));
		for (int s = 0; s < it->plan->nsegs; s++)
			if (it->grp[s] && it->grp[s]->gid == sb)
			{
				const sift_grp *sg = it->sure && it->sure[s] ? sift_seek_eq(it->sure[s], sb) : NULL;

				iter_merge(it, s, it->grp[s], false, bridge ? &mask : NULL);
				if (sg)
					iter_merge(it, s, sg, true, bridge ? &mask : NULL);
			}
		iter_merge_wbuf(it, sb);
		it->next_sb = sb + 1;
		it->plan->stats.sb_scanned++;
		{
			uint64		any = 0;

			for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
				any |= it->pages[wd];
			if (any)
			{
				it->sb = sb;
				it->page = 0;
				return true;
			}
		}
	}
	return false;
}

/* Next set page at or after it->page; SIFT_SB_PAGES when none */
static int
iter_next_page(const SiftMatchIter *it)
{
	for (int wd = it->page / 64; wd < SIFT_PAGEMASK_WORDS; wd++)
	{
		uint64		m = it->pages[wd] & (wd == it->page / 64 ? ~UINT64CONST(0) << (it->page & 63) : ~UINT64CONST(0));

		if (m)
			return wd * 64 + pg_rightmost_one_pos64(m);
	}
	return SIFT_SB_PAGES;
}

bool
sift_iter_next(SiftMatchIter *it, SiftPageMatch *out)
{
	int			page = iter_next_page(it);

	if (page == SIFT_SB_PAGES)
	{
		if (!iter_load_sb(it))
			return false;
		page = iter_next_page(it);
	}
	out->blk = (BlockNumber) it->sb << SIFT_SB_SHIFT | page;
	memcpy(out->offmask, it->om[page], sizeof(out->offmask));
	memset(out->sure, 0, sizeof(out->sure));
	memset(out->attr_sure, 0, sizeof(out->attr_sure));
	if (it->apages[page / 64] >> (page & 63) & 1)
		memcpy(out->attr_sure, it->aom[page], sizeof(out->attr_sure));
	out->recheck = (it->heap[page / 64] >> (page & 63) & 1);
	if (out->recheck && it->spages[page / 64] >> (page & 63) & 1)
	{
		uint64		undecided = 0;

		memcpy(out->sure, it->som[page], sizeof(out->sure));
		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			undecided |= out->offmask[k] & ~out->sure[k];
		out->recheck = undecided != 0;
	}
	it->page = page + 1;
	return true;
}
