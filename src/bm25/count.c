/*
 * bm25/count.c - count(*) of the visible matches and their pages.
 */

#include "bm25/eval/eval.h"
#include "bm25/eval/int.h"
#include "bm25/segment/segment.h"
#include "core/hash.h"
#include "core/memtrack.h"

typedef struct CountCtx
{
	SiftPlan   *plan;
	SiftVis    *vis;
	SiftVerifyFn verify;
	void	   *arg;
	MemoryContext tmpcx;
	uint32		sb;				/* the superblock allvis belongs to */
	uint64		allvis[SIFT_PAGEMASK_WORDS];
} CountCtx;

/* The all-visible pages of superblock sb, read once per superblock */
static const uint64 *
allvisible(CountCtx *cc, uint32 sb)
{
	if (sb != cc->sb)
	{
		cc->sb = sb;
		sift_vis_sb_mask(cc->vis, sb, cc->allvis);
	}
	return cc->allvis;
}

/* Keeps the visible offsets of a page of candidates: the VM bit decides an all-visible page, else the heap */
static int
visible_offsets(CountCtx *cc, BlockNumber blk, uint64 *offmask)
{
	uint32		page = blk & (SIFT_SB_PAGES - 1);

	return allvisible(cc, sift_block_sb(blk))[page / 64] >> (page % 64) & 1 ? sift_offmask_popcount(offmask, 1) :
		sift_vis_filter_page(cc->vis, blk, offmask);
}

/*
 * Matches of a page with a phrase: the candidates the index does not decide are read and rechecked, the
 * others only checked for visibility; the offsets that pass stay in the mask
 */
static int
recheck_page(CountCtx *cc, SiftPageMatch *pm)
{
	bool		attrs = cc->plan->nattrs > 0;
	uint64		sure[SIFT_OFFMASK_WORDS],
				any = 0;
	int			n = 0;

	for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
	{
		sure[wd] = pm->recheck ? pm->sure[wd] : pm->offmask[wd];
		if (attrs)
			sure[wd] &= pm->attr_sure[wd];
		any |= sure[wd];
		for (uint64 m = pm->offmask[wd] & ~sure[wd]; m; m &= m - 1)
		{
			ItemPointerData tid;
			text	   *doc = NULL;
			MemoryContext old = MemoryContextSwitchTo(cc->tmpcx);

			bool		doc_needed = pm->recheck && !(pm->sure[wd] & (m & -m));

			ItemPointerSet(&tid, pm->blk, wd * 64 + pg_rightmost_one_pos64(m) + 1);
			cc->plan->stats.candidates++;
			if (cc->verify(cc->arg, &tid, doc_needed, &doc) && (!doc_needed || doc_pass(cc->plan, doc, NULL)))
				n++;
			else
				pm->offmask[wd] &= ~(m & -m);
			MemoryContextSwitchTo(old);
			MemoryContextReset(cc->tmpcx);
		}
	}
	if (any)
	{
		uint64		seen[SIFT_OFFMASK_WORDS];

		memcpy(seen, sure, sizeof(seen));
		n += visible_offsets(cc, pm->blk, sure);
		for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
			pm->offmask[wd] &= ~(seen[wd] & ~sure[wd]);
	}
	return n;
}

/* The visible matches of the superblock ranges next hands out (next may be NULL: all), page by page */
static int64
eval_pages(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg, SiftPageFn fn, SiftPageStepFn step,
		   void *fnarg, SiftNextRangeFn next, void *next_arg)
{
	CountCtx	cc = {plan, vis, verify, arg, sift_mem_allocset_create(CurrentMemoryContext, "sift count"), UINT32_MAX};
	SiftMatchIter *it = sift_iter_begin(plan);
	SiftPageMatch pm;
	int64		n = 0;

	if (next)
		sift_iter_ranges(it, next, next_arg);

	while (sift_iter_next(it, &pm))
	{
		int			left;

		CHECK_FOR_INTERRUPTS();
		left = pm.recheck || plan->nattrs ? recheck_page(&cc, &pm) : visible_offsets(&cc, pm.blk, pm.offmask);
		if (left == 0)
			continue;
		n += left;
		if (step)
		{
			if (!step(fnarg, pm.blk, pm.offmask))
				break;
		}
		else
			fn(fnarg, pm.blk, pm.offmask);
	}
	sift_iter_end(it);
	MemoryContextDelete(cc.tmpcx);
	plan->stats.verified = n;
	return n;
}

int64
sift_eval_pages(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg, SiftPageFn fn, void *fnarg)
{
	return eval_pages(plan, vis, verify, arg, fn, NULL, fnarg, NULL, NULL);
}

int64
sift_eval_pages_ranges(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
					   SiftPageStepFn fn, void *fnarg, SiftNextRangeFn next, void *next_arg)
{
	/* A range owns its iterator and phrase cursors. Only the binding survives the range. */
	SiftPlan	range = *plan;
	int64		n;

	range.mcxt = CurrentMemoryContext;
	n = eval_pages(&range, vis, verify, arg, NULL, fn, fnarg, next, next_arg);
	plan->stats = range.stats;
	return n;
}

static void
count_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
}

/*
 * The visible matches of one segment's group of a superblock, counted where they lie in the group: the
 * all-visible pages of a clean group in one pass, the others page by page. A filter drops the pages it does not keep and
 * counts the offsets of an exact page it keeps (a page it keeps whole still counts in the pass). With delta, the live postings of the group
 * are counted already (the term's df over the segment) and the result is what the pages the heap decides add to
 * or take off them
 */
static int64
count_group(CountCtx *cc, SiftSegment *seg, const sift_grp *g, const SiftFilterSB *fs, bool delta)
{
	const uint8 *off = g->off;
	const uint64 *allvis = allvisible(cc, g->gid);
	/* bitmap kernels read all 4 words even when SIFT_SB_SHIFT < 8 */
	uint64		want[4] = {0},
				bulk[4] = {0};
	int64		n = 0;
	bool		dirty = (seg->entry.flags & SIFT_SEG_DIRTY) && sift_seg_sb_dirty(seg, g->gid);

	for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
	{
		want[wd] = fs ? g->pages[wd] & fs->pages[wd] : g->pages[wd];
		bulk[wd] = want[wd] & allvis[wd] & (fs ? fs->lossy[wd] : ~UINT64CONST(0));
	}
	if (!delta)
		n = dirty ? sift_seg_live_count(seg, g, bulk) : sift_grp_count_mask(g, bulk);
	for (int wd = 0; wd < SIFT_PAGEMASK_WORDS && memcmp(bulk, want, sizeof(bulk)) != 0; wd++)
		for (uint64 m = g->pages[wd]; m; m &= m - 1, off += g->w)
		{
			int			page = wd * 64 + pg_rightmost_one_pos64(m);
			uint64		mask[SIFT_OFFMASK_WORDS] = {0};

			if ((bulk[wd] >> (page & 63) & 1) || !(want[wd] >> (page & 63) & 1))
				continue;
			memcpy(mask, off, g->w);
			if (fs && !filter_page_mask(cc->plan->filter, fs, page, mask))
				continue;
			if (dirty && sift_seg_live_mask(seg, g->gid, page, mask) == 0)
				continue;
			n -= delta ? sift_offmask_popcount(mask, 1) : 0;
			n += visible_offsets(cc, (BlockNumber) g->gid << SIFT_SB_SHIFT | page, mask);
		}
	sift_sr_release(&seg->sr);
	return n;
}

/*
 * The live postings of a plan that is one plain term, from the segments' counts of them (a term's df less its dead postings), or -1
 * when the plan is another or a segment cannot say: a segment with vacuumed docs of format 1, or whose table of dead postings a
 * VACUUM is changing
 */
static int64
count_by_df(const SiftPlan *plan)
{
	const EvalLeaf *l;
	int64		n = 0;

	if (plan->root->kind != EN_LEAF || plan->filter)
		return -1;
	l = &plan->leaves[plan->root->leaf];
	if (l->m != NULL || l->phrase != NULL)
		return -1;
	for (int s = 0; s < plan->nsegs; s++)
	{
		if (l->nterms[s] > 1 || !sift_seg_live_stable(plan->seg[s]))
			return -1;
		n += l->nterms[s] ? l->terms[s][0].info.ldf : 0;
	}
	return n;
}

/*
 * count(*) of a plan the bitmaps decide alone, without the write buffers' matches: no page is copied. A plan that is one term
 * starts from the segments' counts of its live postings and corrects them for the pages the heap decides, so a superblock with
 * vacuumed docs and all-visible pages costs what a clean one does; a VACUUM that changed a segment meanwhile has the count redone
 * from the liveness rows
 */
static int64
count_visible(SiftPlan *plan, SiftVis *vis, SiftNextRangeFn next, void *next_arg)
{
	CountCtx	cc = {.plan = plan,.vis = vis,.sb = UINT32_MAX};
	SiftMatchIter *it;
	int64		n;
	bool		delta;
	uint32		sb;

	SIFT_TEST_GATE_INVAL(sift_test_count_gate, 1);
	n = next ? -1 : count_by_df(plan);
	delta = n >= 0;
retry:
	it = sift_iter_begin(plan);
	n = delta ? n : 0;
	if (next)
		sift_iter_ranges(it, next, next_arg);
	while (iter_find_sb(it, &sb))
	{
		for (int s = 0; s < plan->nsegs; s++)
			if (it->grp[s] && it->grp[s]->gid == sb)
				n += count_group(&cc, plan->seg[s], it->grp[s], iter_filter_sb(it), delta);
		it->next_sb = sb + 1;
		plan->stats.sb_scanned++;
	}
	sift_iter_end(it);
	for (int s = 0; delta && s < plan->nsegs; s++)
		if (!sift_seg_live_stable(plan->seg[s]))
		{
			delta = false;
			goto retry;
		}
	plan->stats.verified = n;
	return n;
}

int64
sift_eval_count_ranges(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
					   SiftNextRangeFn next, void *next_arg)
{
	if (!plan->heap && !plan->bridge && plan->npleaf == 0 && plan->nmhit == 0 && plan->nattrs == 0)
		return count_visible(plan, vis, next, next_arg);
	return eval_pages(plan, vis, verify, arg, count_page, NULL, NULL, next, next_arg);
}

int64
sift_eval_count(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg)
{
	return sift_eval_count_ranges(plan, vis, verify, arg, NULL, NULL);
}

static inline uint64
group_hash(const int64 *keys, uint8 nullmask, int nkeys)
{
	uint64		h = sift_fmix64((uint64) nullmask ^ UINT64CONST(0x9e3779b97f4a7c15));

	for (int i = 0; i < nkeys; i++)
		h = sift_fmix64(h ^ (uint64) keys[i]);
	return h;
}

static inline bool
group_eq(const SiftGroupCounts *gc, int idx, const int64 *keys, uint8 nullmask)
{
	const int64 *k = gc->keys + (Size) idx * gc->nkeys;

	if (gc->nulls[idx] != nullmask)
		return false;
	for (int i = 0; i < gc->nkeys; i++)
		if (k[i] != keys[i])
			return false;
	return true;
}

static void
group_counts_grow(SiftGroupCounts *gc)
{
	int			new_cap = gc->cap == 0 ? 64 : gc->cap * 2;
	uint32		new_htcap = gc->htcap == 0 ? 128 : gc->htcap * 2;
	uint32		mask = new_htcap - 1;
	uint32	   *new_slots;

	if (gc->cap == 0)
	{
		/* check-memory: allow bounded by work_mem in count_path */
		gc->keys = palloc((Size) new_cap * gc->nkeys * sizeof(int64));
		/* check-memory: allow bounded by work_mem in count_path */
		gc->nulls = palloc((Size) new_cap * sizeof(uint8));
		/* check-memory: allow bounded by work_mem in count_path */
		gc->counts = palloc((Size) new_cap * sizeof(int64));
	}
	else
	{
		/* check-memory: allow bounded by work_mem in count_path */
		gc->keys = repalloc(gc->keys, (Size) new_cap * gc->nkeys * sizeof(int64));
		/* check-memory: allow bounded by work_mem in count_path */
		gc->nulls = repalloc(gc->nulls, (Size) new_cap * sizeof(uint8));
		/* check-memory: allow bounded by work_mem in count_path */
		gc->counts = repalloc(gc->counts, (Size) new_cap * sizeof(int64));
	}
	/* check-memory: allow bounded by work_mem in count_path */
	new_slots = palloc0((Size) new_htcap * sizeof(uint32));
	for (int i = 0; i < gc->ngroups; i++)
	{
		uint32		h = (uint32) (group_hash(gc->keys + (Size) i * gc->nkeys, gc->nulls[i], gc->nkeys) & mask);

		while (new_slots[h] != 0)
			h = (h + 1) & mask;
		new_slots[h] = (uint32) i + 1;
	}
	if (gc->slots)
		pfree(gc->slots);
	gc->slots = new_slots;
	gc->cap = new_cap;
	gc->htcap = new_htcap;
}

static void
group_counts_add(SiftGroupCounts *gc, const int64 *keys, uint8 nullmask)
{
	uint32		mask,
				h;

	if (gc->ngroups == gc->cap)
		group_counts_grow(gc);
	mask = gc->htcap - 1;
	h = (uint32) (group_hash(keys, nullmask, gc->nkeys) & mask);
	while (gc->slots[h] != 0)
	{
		int			idx = (int) (gc->slots[h] - 1);

		if (group_eq(gc, idx, keys, nullmask))
		{
			gc->counts[idx]++;
			return;
		}
		h = (h + 1) & mask;
	}
	{
		int			idx = gc->ngroups++;

		memcpy(gc->keys + (Size) idx * gc->nkeys, keys, (Size) gc->nkeys * sizeof(int64));
		gc->nulls[idx] = nullmask;
		gc->counts[idx] = 1;
		gc->slots[h] = (uint32) idx + 1;
	}
}

/* Reads group keys for one slot from loaded SiftAttrBlocks; false if any key is SIFT_AV_UNKNOWN */
static inline bool
attr_read_group(const SiftAttrBlock *attr_blk, const int *gcols, int ngcols, int pg, int slot,
				int64 *keys, uint8 *nullmask)
{
	uint8		nm = 0;

	for (int i = 0; i < ngcols; i++)
	{
		const SiftAttrBlock *ab = &attr_blk[gcols[i]];
		int64		v = 0;
		int			st = slot < ab->nslots[pg] ? sift_attr_get(ab, pg, slot, &v) : SIFT_AV_UNKNOWN;

		if (st == SIFT_AV_UNKNOWN)
			return false;
		if (st == SIFT_AV_NULL)
		{
			keys[i] = 0;
			nm |= (uint8) (1U << i);
		}
		else
			keys[i] = v;
	}
	*nullmask = nm;
	return true;
}

static int64
attr_group_count_bits(const SiftAttrBlock *attr_blk, const int *gcols, int ngcols, int pg,
					  const uint64 *src, const uint64 *src2, uint64 *out_mask, bool clear_matched,
					  SiftGroupCounts *gc)
{
	int64		added = 0;

	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		for (uint64 bits = src2 ? (src[k] & src2[k]) : src[k]; bits; bits &= bits - 1)
		{
			int			bit = pg_rightmost_one_pos64(bits);
			int			slot = k * 64 + bit;
			int64		keys[SIFT_ATTR_MAXCOLS];
			uint8		nullmask = 0;

			if (attr_read_group(attr_blk, gcols, ngcols, pg, slot, keys, &nullmask))
			{
				group_counts_add(gc, keys, nullmask);
				added++;
				if (clear_matched)
					out_mask[k] &= ~(UINT64CONST(1) << bit);
			}
			else if (!clear_matched)
				out_mask[k] |= UINT64CONST(1) << bit;
		}
	return added;
}

/* Grouped count over one segment's group of a superblock, reading INCLUDE attrs directly and checking VM */
static int64
count_group_grouped(CountCtx *cc, SiftSegment *seg, const sift_grp *g, const SiftFilterSB *fs,
					const int *gcols, int ngcols, SiftGroupVerifyFn verify, void *arg, SiftGroupCounts *gc)
{
	const SiftPlan *plan = cc->plan;
	const uint8 *off = g->off;
	bool		dirty = (seg->entry.flags & SIFT_SEG_DIRTY) && sift_seg_sb_dirty(seg, g->gid);
	int			seg_ncols = sift_seg_attr_ncols(seg);
	bool		all_gcols_in_seg = true;
	uint8		need_cols = 0;
	SiftDocChunk dc;
	bool		has_dc = false;
	SiftAttrBlock attr_blk[SIFT_ATTR_MAXCOLS];
	int			cur_block = -1;
	int64		total = 0;

	if (plan->nattrs > 0 && seg_ncols > 0 && sift_seg_attr_excludes(seg, g->gid, plan->attrs, plan->nattrs))
	{
		sift_sr_release(&seg->sr);
		return 0;
	}
	for (int i = 0; i < ngcols; i++)
	{
		if (gcols[i] < seg_ncols)
			need_cols |= (uint8) (1U << gcols[i]);
		else
			all_gcols_in_seg = false;
	}
	for (int t = 0; t < plan->nattrs; t++)
		if (plan->attrs[t].col < seg_ncols)
			need_cols |= (uint8) (1U << plan->attrs[t].col);
	if (need_cols != 0)
		has_dc = sift_seg_docs(seg, g->gid, &dc);

	for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
		for (uint64 m = g->pages[wd]; m; m &= m - 1, off += g->w)
		{
			int			page = wd * 64 + pg_rightmost_one_pos64(m);
			BlockNumber blk = ((BlockNumber) g->gid << SIFT_SB_SHIFT) | page;
			uint64		mask[SIFT_OFFMASK_WORDS] = {0},
						unknown[SIFT_OFFMASK_WORDS] = {0},
						known[SIFT_OFFMASK_WORDS] = {0};
			uint64		any_mask = 0,
						any_known = 0;
			int			b = page / SIFT_BLK_PAGES,
						pg = page % SIFT_BLK_PAGES;

			memcpy(mask, off, g->w);
			if (fs && !filter_page_mask(plan->filter, fs, page, mask))
				continue;
			if (dirty && sift_seg_live_mask(seg, g->gid, page, mask) == 0)
				continue;
			if (has_dc && b != cur_block)
			{
				for (int col = 0; col < seg_ncols; col++)
					if (need_cols & (1U << col))
						sift_seg_block_attr(seg, &dc, b, UINT32_MAX, col, &attr_blk[col]);
				cur_block = b;
			}
			for (int t = 0; t < plan->nattrs; t++)
			{
				int			col = plan->attrs[t].col;

				sift_seg_attr_page_mask(has_dc && col < seg_ncols ? &attr_blk[col] : NULL,
										pg, &plan->attrs[t], mask, unknown);
			}
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				any_mask |= mask[k];
			if (!any_mask)
				continue;
			if (!has_dc || !all_gcols_in_seg)
			{
				for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
					unknown[k] = mask[k];
			}
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			{
				known[k] = mask[k] & ~unknown[k];
				any_known |= known[k];
			}
			if (any_known && visible_offsets(cc, blk, known) > 0)
				total += attr_group_count_bits(attr_blk, gcols, ngcols, pg, known, NULL, unknown, false, gc);
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				for (uint64 bits = mask[k] & unknown[k]; bits; bits &= bits - 1)
				{
					ItemPointerData tid;
					int64		keys[SIFT_ATTR_MAXCOLS];
					uint8		nullmask = 0;

					ItemPointerSet(&tid, blk, k * 64 + pg_rightmost_one_pos64(bits) + 1);
					cc->plan->stats.candidates++;
					if (verify(arg, &tid, false, NULL, keys, &nullmask))
					{
						group_counts_add(gc, keys, nullmask);
						total++;
					}
				}
		}
	sift_sr_release(&seg->sr);
	return total;
}

/* Fast grouped count when no phrases or tidbridge are present: walks segments + wbuf directly */
static int64
count_grouped_visible(SiftPlan *plan, SiftVis *vis, const int *gcols, int ngcols,
					  SiftGroupVerifyFn verify, void *arg, SiftGroupCounts *gc)
{
	CountCtx	cc = {.plan = plan,.vis = vis,.sb = UINT32_MAX};
	SiftMatchIter *it = sift_iter_begin(plan);
	uint32		sb;
	int64		total = 0;

	while (iter_find_sb(it, &sb))
	{
		for (int s = 0; s < plan->nsegs; s++)
			if (it->grp[s] && it->grp[s]->gid == sb)
				total += count_group_grouped(&cc, plan->seg[s], it->grp[s], iter_filter_sb(it),
											 gcols, ngcols, verify, arg, gc);
		for (; it->mpos < plan->nmhit && sift_block_sb(sift_key_block(plan->mhit[it->mpos].key)) == sb; it->mpos++)
		{
			ItemPointerData tid;
			int64		keys[SIFT_ATTR_MAXCOLS];
			uint8		nullmask = 0;

			sift_key_to_tid(plan->mhit[it->mpos].key, &tid);
			plan->stats.candidates++;
			if (verify(arg, &tid, false, NULL, keys, &nullmask))
			{
				group_counts_add(gc, keys, nullmask);
				total++;
			}
		}
		it->next_sb = sb + 1;
		plan->stats.sb_scanned++;
	}
	sift_iter_end(it);
	plan->stats.verified = total;
	return total;
}

/* Grouped count with phrase rechecks or tidbridge: uses sift_iter_next, reading segment attrs for sure offsets */
static int64
count_grouped_pages(SiftPlan *plan, SiftVis *vis, const int *gcols, int ngcols,
					SiftGroupVerifyFn verify, void *arg, SiftGroupCounts *gc)
{
	CountCtx	cc = {plan, vis, NULL, NULL, sift_mem_allocset_create(CurrentMemoryContext, "sift group count"), UINT32_MAX};
	SiftMatchIter *it = sift_iter_begin(plan);
	SiftPageMatch pm;
	int64		total = 0;

	while (sift_iter_next(it, &pm))
	{
		uint64		sure[SIFT_OFFMASK_WORDS],
					any = 0;

		CHECK_FOR_INTERRUPTS();
		for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
		{
			sure[wd] = pm.recheck ? pm.sure[wd] : pm.offmask[wd];
			if (plan->nattrs)
				sure[wd] &= pm.attr_sure[wd];
			any |= sure[wd];
			for (uint64 m = pm.offmask[wd] & ~sure[wd]; m; m &= m - 1)
			{
				ItemPointerData tid;
				text	   *doc = NULL;
				int64		keys[SIFT_ATTR_MAXCOLS];
				uint8		nullmask = 0;
				bool		doc_needed = pm.recheck && !(pm.sure[wd] & (m & -m));
				MemoryContext old = MemoryContextSwitchTo(cc.tmpcx);
				bool		pass;

				ItemPointerSet(&tid, pm.blk, wd * 64 + pg_rightmost_one_pos64(m) + 1);
				plan->stats.candidates++;
				pass = verify(arg, &tid, doc_needed, &doc, keys, &nullmask) &&
					(!doc_needed || doc_pass(plan, doc, NULL));
				MemoryContextSwitchTo(old);
				MemoryContextReset(cc.tmpcx);
				if (pass)
				{
					group_counts_add(gc, keys, nullmask);
					total++;
				}
			}
		}
		if (any && visible_offsets(&cc, pm.blk, sure) > 0)
		{
			uint32		sb = sift_block_sb(pm.blk);
			int			page = pm.blk & (SIFT_SB_PAGES - 1),
						b = page / SIFT_BLK_PAGES,
						pg = page % SIFT_BLK_PAGES;

			for (int s = 0; s < plan->nsegs; s++)
			{
				SiftSegment *seg = plan->seg[s];
				int			seg_ncols = sift_seg_attr_ncols(seg);
				SiftDocChunk dc;
				uint64		live[SIFT_OFFMASK_WORDS];
				uint64		hit_any = 0;
				bool		all_in = true;
				SiftAttrBlock attr_blk[SIFT_ATTR_MAXCOLS];

				if (sb < seg->hdr->sb_lo || sb > seg->hdr->sb_hi)
					continue;
				for (int i = 0; i < ngcols; i++)
					if (gcols[i] >= seg_ncols)
						all_in = false;
				if (!all_in || !sift_seg_docs(seg, sb, &dc))
				{
					sift_sr_release(&seg->sr);
					continue;
				}
				sift_seg_page_live(seg, &dc, page, live);
				for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
					hit_any |= sure[k] & live[k];
				if (hit_any)
				{
					for (int i = 0; i < ngcols; i++)
						sift_seg_block_attr(seg, &dc, b, 1U << pg, gcols[i], &attr_blk[gcols[i]]);
					total += attr_group_count_bits(attr_blk, gcols, ngcols, pg, sure, live, sure, true, gc);
				}
				sift_sr_release(&seg->sr);
			}
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				for (uint64 bits = sure[k]; bits; bits &= bits - 1)
				{
					ItemPointerData tid;
					int64		keys[SIFT_ATTR_MAXCOLS];
					uint8		nullmask = 0;

					ItemPointerSet(&tid, pm.blk, k * 64 + pg_rightmost_one_pos64(bits) + 1);
					plan->stats.candidates++;
					if (verify(arg, &tid, false, NULL, keys, &nullmask))
					{
						group_counts_add(gc, keys, nullmask);
						total++;
					}
				}
		}
	}
	sift_iter_end(it);
	MemoryContextDelete(cc.tmpcx);
	plan->stats.verified = total;
	return total;
}

int64
sift_eval_count_grouped(SiftPlan *plan, SiftVis *vis, const int *gcols, int ngcols,
						SiftGroupVerifyFn verify, void *arg, SiftGroupCounts *gc)
{
	memset(gc, 0, sizeof(*gc));
	gc->nkeys = ngcols;
	if (!plan->heap && !plan->bridge && plan->npleaf == 0)
		return count_grouped_visible(plan, vis, gcols, ngcols, verify, arg, gc);
	return count_grouped_pages(plan, vis, gcols, ngcols, verify, arg, gc);
}
