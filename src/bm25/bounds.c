/*
 * bm25/bounds.c - opens the ranker: the score bounds of the leaves per superblock and the units in descending bound order.
 */
#include "core/host.h"

#include <math.h>

#include "bm25/rank/int.h"
#include "bm25/kernels/kernels.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING
int			sift_test_rank_mode = -1;
SiftRankStats sift_rank_stats;
#endif

/* The cursor a leaf is found by in the kids of the root OR: found by a scan up to this many, else by a bisection of them sorted by pointer */
#define LEAF_MAP_SCAN	16

typedef struct LeafCur
{
	const sift_cur *cur;
	int			leaf;
} LeafCur;

static int
leafcur_cmp(const void *a, const void *b)
{
	const LeafCur *x = a,
			   *y = b;

	if (x->cur != y->cur)
		return (uintptr_t) x->cur < (uintptr_t) y->cur ? -1 : 1;
	return x->leaf < y->leaf ? -1 : x->leaf > y->leaf;
}

/* The bounds of one leaf in segment s: the max over its terms per SB */
static void
leaf_bounds(SiftPlan *p, RankSeg *rs, int leaf, MemoryContext cx)
{
	const EvalLeaf *l = &p->leaves[leaf];
	LeafUB	   *out = &rs->lub[leaf];
	int			nt = l->nterms[rs->s];
	GidEnt	   *heap;
	int		   *hit,
			   *cnt,
			   *pos;
	const SiftGroupBounds **gb;
	float4	   *w;
	int			nh = 0;
	Size		cap = 64,
				nout = 0;
	GidUB	   *list;

	if (nt == 0)
	{
		out->n = 0;
		out->list = NULL;
		return;
	}
	if (nt == 1)
	{
		int			n;
		const SiftGroupBounds *g = sift_post_bounds(rs->cs.leafpc[leaf][0], &n);
		float4		wt = sift_leaf_ub_weight(p, l, rs->s, l->terms[rs->s][0].w);
		uint64		post_off = (l->terms[rs->s][0].info.flags & SIFT_TERM_INLINE) ? UINT64_MAX : l->terms[rs->s][0].info.post_off;
		SiftSegment *seg = p->seg[rs->s];

		/* check-memory: allow at most one GidUB per superblock of the leaf in one segment */
		list = MemoryContextAllocHuge(cx, Max((Size) n, 1) * sizeof(GidUB));
		for (int j = 0; j < n; j++)
		{
			uint8		eff[SIFT_BLKS_PER_SB];
			const uint8 *bb;

			if ((j & 1023) == 0)
				CHECK_FOR_INTERRUPTS();
			bb = term_blk_bounds(seg, rs->has_live_bounds, post_off, g[j].gid, g[j].blk_bound, eff);
			list[j].gid = g[j].gid;
			memset(list[j].ub, 0, sizeof(list[j].ub));
			sift_kern->ub_accum(list[j].ub, bb, wt, SIFT_BLKS_PER_SB);
		}
		out->n = n;
		out->list = list;
		return;
	}
	heap = palloc(nt * sizeof(GidEnt));
	hit = palloc(nt * sizeof(int));
	gb = palloc(nt * sizeof(SiftGroupBounds *));
	cnt = palloc(nt * sizeof(int));
	pos = palloc0(nt * sizeof(int));
	w = palloc(nt * sizeof(float4));
	for (int i = 0; i < nt; i++)
	{
		gb[i] = sift_post_bounds(rs->cs.leafpc[leaf][i], &cnt[i]);
		w[i] = sift_leaf_ub_weight(p, l, rs->s, l->terms[rs->s][i].w);
		if (cnt[i] > 0)
		{
			heap[nh++] = (GidEnt) {gb[i][0].gid, i};
			cap = Max(cap, (Size) cnt[i]);
		}
	}
	/* check-memory: allow at most one GidUB per distinct superblock of the leaf in one segment */
	list = MemoryContextAllocHuge(cx, cap * sizeof(GidUB));
	gidheap_build(heap, nh);
	while (nh > 0)
	{
		uint32		gid = heap[0].gid;
		int			nhit = 0;
		GidUB		u = {.gid = gid};

		if ((nout & 1023) == 0)
			CHECK_FOR_INTERRUPTS();

		for (; nh > 0 && heap[0].gid == gid; nhit++)
		{
			int			i = hit[nhit] = heap[0].idx;
			float4		v[SIFT_BLKS_PER_SB] = {0};
			uint8		eff[SIFT_BLKS_PER_SB];
			uint64		post_off = (l->terms[rs->s][i].info.flags & SIFT_TERM_INLINE) ? UINT64_MAX : l->terms[rs->s][i].info.post_off;
			const uint8 *bb = term_blk_bounds(p->seg[rs->s], rs->has_live_bounds, post_off, gid, gb[i][pos[i]].blk_bound, eff);

			sift_kern->ub_accum(v, bb, w[i], SIFT_BLKS_PER_SB);
			for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
				u.ub[k] = Max(u.ub[k], v[k]);
			gidheap_top_to(heap, &nh, UINT32_MAX);
		}
		if (nout == cap)
		{
			cap *= 2;
			/* check-memory: allow at most one GidUB per distinct superblock of the leaf in one segment */
			list = repalloc_huge(list, cap * sizeof(GidUB));
		}
		list[nout++] = u;
		for (int k = 0; k < nhit; k++)
		{
			int			i = hit[k];

			if (++pos[i] < cnt[i])
				gidheap_push(heap, &nh, (GidEnt) {gb[i][pos[i]].gid, i});
		}
	}
	pfree(heap);
	pfree(hit);
	pfree(gb);
	pfree(cnt);
	pfree(pos);
	pfree(w);
	SIFT_INVARIANT(nout <= PG_INT32_MAX, "sift: leaf bounds count %zu exceeds int32", nout);
	out->n = (int) nout;
	out->list = list;
}

/* Does the bounded tree have a possible match in the SB whose leaf bounds are ubp (NULL: no posting of the leaf there)? Leaves that do not score have none: they may match anywhere */
static bool
tree_present(const SiftPlan *p, const EvalNode *n, const float4 *const *ubp)
{
	switch (n->kind)
	{
		case EN_LEAF:
			return !p->leaves[n->leaf].scoring || ubp[n->leaf] != NULL;
		case EN_AND:
			for (int i = 0; i < n->nchild; i++)
				if (n->child[i]->kind != EN_NOT && !tree_present(p, n->child[i], ubp))
					return false;
			return true;
		case EN_OR:
			for (int i = 0; i < n->nchild; i++)
				if (tree_present(p, n->child[i], ubp))
					return true;
			return false;
		default:
			return false;
	}
}

/* Has the bridge a page in scoring block b of the superblock */
static inline bool
bridge_has_block(const SiftTidBridgeSB *bsb, int b)
{
	return (bsb->page_mask[b / 4] >> ((b % 4) * SIFT_BLK_PAGES) & 0xffff) != 0;
}

/* The unit of superblock gid of the segment, when the filter and the bridge keep a document of it and the tree can match there; ubp[leaf] is the leaf's bounds there, NULL for none */
bool
unit_make(const SiftRanker *r, int s, uint32 gid, const float4 *const *ubp, Unit *out)
{
	const SiftPlan *p = r->plan;
	Unit		u = {.seg = s,.gid = gid};
	const SiftFilterSB *fs = p->filter ? sift_filter_sb(p->filter, gid) : NULL;
	const SiftTidBridgeSB *bsb = p->bridge ? sift_tidbridge_probe_sb(p->bridge, gid) : NULL;

	if ((p->filter && !fs) || (p->bridge && !bsb) || !tree_present(p, p->root, ubp))
		return false;
	if (fs && bsb)
	{
		uint64		any = 0;

		for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
			any |= fs->pages[w] & bsb->page_mask[w];
		if (!any)
			return false;
	}
	for (int i = 0; i < p->nleaves; i++)
		if (ubp[i])
			for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
				u.ub[k] += ubp[i][k];
	for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
	{
		/* a block without a page the filter and the bridge both keep scores nothing */
		if ((fs && !sift_filter_has_block(fs, k)) || (bsb && !bridge_has_block(bsb, k)) ||
			(fs && bsb && (((fs->pages[k / 4] & bsb->page_mask[k / 4]) >> ((k % 4) * SIFT_BLK_PAGES)) & 0xffff) == 0))
			u.ub[k] = 0;
		u.maxub = Max(u.maxub, u.ub[k]);
		u.nblk += u.ub[k] > 0;
	}
	*out = u;
	return true;
}

static void
unit_add(SiftRanker *r, int s, uint32 gid, const float4 *const *ubp, Unit **units, int64 *nunits, int64 *cap)
{
	Unit		u;

	if (!unit_make(r, s, gid, ubp, &u))
		return;
	if (*nunits == *cap)
	{
		int64		ncap = Max(64, 2 * *cap);

		if (r->par)
			*units = sift_par_units_grow(r->par, *nunits, ncap, sizeof(Unit));
		else
			/* check-memory: allow at most one Unit per active superblock across segments */
			SIFT_REGROW_HUGE_IN(r->plan->mcxt, *units, (Size) ncap * sizeof(Unit));
		*cap = ncap;
	}
	(*units)[(*nunits)++] = u;
}

/* The term's bounds of superblock gid, NULL when the term has no posting there */
const SiftGroupBounds *
term_bound_find(const RkTerm *t, uint32 gid)
{
	const SiftGroupBounds *b;
	int			lo = 0,
				hi = t->ngb;

	if (t->gb)
		SIFT_BISECT(int, mid, lo, hi, t->gb[mid].gid < gid);
	else
		lo = sift_post_window_seek(t->pc, 0, gid);
	b = lo < t->ngb ? rank_group_bound(t, lo) : NULL;
	return b && b->gid == gid ? b : NULL;
}

/* The bound of a leaf in superblock gid from its terms' own lists (the max over its terms, as leaf_bounds merges them); false when no term has postings there */
bool
leaf_bound_at(const SiftPlan *p, const RankSeg *rs, int leaf, uint32 gid, float4 *ub)
{
	const RkTerm *t = rs->term + rs->first[leaf];
	bool		any = false;

	memset(ub, 0, SIFT_BLKS_PER_SB * sizeof(float4));
	for (int j = 0; j < p->leaves[leaf].nterms[rs->s]; j++)
	{
		const SiftGroupBounds *gb = term_bound_find(&t[j], gid);
		float4		v[SIFT_BLKS_PER_SB] = {0};
		uint8		eff[SIFT_BLKS_PER_SB];
		const uint8 *bb;

		if (gb == NULL)
			continue;
		any = true;
		bb = term_blk_bounds(p->seg[rs->s], rs->has_live_bounds, t[j].post_off, gid, gb->blk_bound, eff);
		sift_kern->ub_accum(v, bb, t[j].ubw, SIFT_BLKS_PER_SB);
		for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
			ub[k] = Max(ub[k], v[k]);
	}
	return any;
}

/* The first superblock entry of the filter at or after sb */
int64
filter_first_sb(const SiftFilter *f, uint32 sb)
{
	int64		lo = 0,
				hi = f->nsb;

	SIFT_BISECT(int64, mid, lo, hi, f->sb[mid].sb < sb);
	return lo;
}

/* The first superblock entry of the bridge at or after sb */
uint32
bridge_first_sb(const SiftTidBridge *br, uint32 sb)
{
	uint32		lo = 0,
				hi = br->nsbs;

	SIFT_BISECT(uint32, mid, lo, hi, br->sbs[mid].sb < sb);
	return lo;
}

/* Upper bound on distinct candidate superblocks in [sb_lo, sb_hi] */
uint64
cand_sb_count(const SiftFilter *f, const SiftTidBridge *br, uint32 sb_lo, uint32 sb_hi)
{
	uint64		n = PG_UINT64_MAX;

	if (sb_lo > sb_hi)
		return 0;
	if (f)
	{
		int64		lo = filter_first_sb(f, sb_lo);
		int64		hi = sb_hi == UINT32_MAX ? f->nsb : filter_first_sb(f, sb_hi + 1);

		n = Min(n, (uint64) (hi - lo));
	}
	if (br)
	{
		uint32		lo = bridge_first_sb(br, sb_lo);
		uint32		hi = sb_hi == UINT32_MAX ? br->nsbs : bridge_first_sb(br, sb_hi + 1);

		n = Min(n, (uint64) (hi - lo));
	}
	return n == PG_UINT64_MAX ? 0 : n;
}

void
cand_iter_init(SiftCandIter *it, const SiftFilter *f, const SiftTidBridge *br, uint32 sb_lo, uint32 sb_hi)
{
	it->flt = f;
	it->br = br;
	it->fi = f ? filter_first_sb(f, sb_lo) : 0;
	it->bi = br ? bridge_first_sb(br, sb_lo) : 0;
	it->sb_hi = sb_lo > sb_hi ? 0 : sb_hi;
	if (sb_lo > sb_hi)
	{
		if (f)
			it->fi = f->nsb;
		if (br)
			it->bi = br->nsbs;
	}
}

uint32
cand_iter_next(SiftCandIter *it)
{
	if (it->flt && it->br)
	{
		while (it->fi < it->flt->nsb && it->bi < it->br->nsbs)
		{
			uint32		fsb = it->flt->sb[it->fi].sb;
			uint32		bsb = it->br->sbs[it->bi].sb;

			if (fsb > it->sb_hi || bsb > it->sb_hi)
				return UINT32_MAX;
			if (fsb < bsb)
				it->fi++;
			else if (bsb < fsb)
				it->bi++;
			else
			{
				const SiftFilterSB *fs = &it->flt->sb[it->fi++];
				const SiftTidBridgeSB *bs = &it->br->sbs[it->bi++];
				uint64		any = 0;

				for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
					any |= fs->pages[w] & bs->page_mask[w];
				if (any)
					return fsb;
			}
		}
		return UINT32_MAX;
	}
	if (it->flt)
	{
		if (it->fi < it->flt->nsb && it->flt->sb[it->fi].sb <= it->sb_hi)
			return it->flt->sb[it->fi++].sb;
		return UINT32_MAX;
	}
	if (it->br)
	{
		if (it->bi < it->br->nsbs && it->br->sbs[it->bi].sb <= it->sb_hi)
			return it->br->sbs[it->bi++].sb;
		return UINT32_MAX;
	}
	return UINT32_MAX;
}

/* Units of one segment, ascending gid: the candidate superblocks of filter/bridge, the bounds of the leaves read from the terms' lists there */
static void
seg_units_cand(SiftRanker *r, RankSeg *rs, Unit **units, int64 *nunits, int64 *cap)
{
	SiftPlan   *p = r->plan;
	const SiftSegHeaderData *h = p->seg[rs->s]->hdr;
	const float4 **ubp = palloc(Max(p->nleaves, 1) * sizeof(float4 *));
	float4	  (*buf)[SIFT_BLKS_PER_SB] = palloc(Max(p->nleaves, 1) * sizeof(*buf));
	SiftCandIter ci;
	uint32		gid,
				steps = 0;

	cand_iter_init(&ci, p->filter, p->bridge, h->sb_lo, h->sb_hi);
	while ((gid = cand_iter_next(&ci)) != UINT32_MAX)
	{
		if ((steps++ & 1023) == 0)
			CHECK_FOR_INTERRUPTS();
		for (int l = 0; l < p->nleaves; l++)
			ubp[l] = p->leaves[l].scoring && leaf_bound_at(p, rs, l, gid, buf[l]) ? buf[l] : NULL;
		unit_add(r, rs->s, gid, ubp, units, nunits, cap);
	}
	pfree(ubp);
	pfree(buf);
}

/* Units of one segment, ascending gid: the leaf lists merged (a heap of them by the gid they stand on) and the tree evaluated per SB */
static void
seg_units(SiftRanker *r, RankSeg *rs, Unit **units, int64 *nunits, int64 *cap)
{
	SiftPlan   *p = r->plan;
	int			nl = Max(p->nleaves, 1),
				nh = 0;
	const float4 **ubp;
	GidEnt	   *heap;
	int		   *hit;

	if (rs->inverted)
		return seg_units_cand(r, rs, units, nunits, cap);
	ubp = palloc0(nl * sizeof(float4 *));
	heap = palloc(nl * sizeof(GidEnt));
	hit = palloc(nl * sizeof(int));
	for (int i = 0; i < p->nleaves; i++)
		if (rs->lub[i].pos < rs->lub[i].n)
			heap[nh++] = (GidEnt) {rs->lub[i].list[rs->lub[i].pos].gid, i};
	gidheap_build(heap, nh);
	for (uint32 steps = 0; nh > 0; steps++)
	{
		uint32		gid = heap[0].gid;
		int			nhit = 0;

		if ((steps & 1023) == 0)
			CHECK_FOR_INTERRUPTS();

		for (; nh > 0 && heap[0].gid == gid; nhit++)
		{
			LeafUB	   *l = &rs->lub[hit[nhit] = heap[0].idx];

			ubp[hit[nhit]] = l->list[l->pos].ub;
			gidheap_top_to(heap, &nh, UINT32_MAX);
		}
		unit_add(r, rs->s, gid, ubp, units, nunits, cap);
		for (int k = 0; k < nhit; k++)
		{
			LeafUB	   *l = &rs->lub[hit[k]];

			ubp[hit[k]] = NULL;
			if (++l->pos < l->n)
			{
				gidheap_push(heap, &nh, (GidEnt) {l->list[l->pos].gid, hit[k]});
			}
		}
	}
	pfree(ubp);
	pfree(heap);
	pfree(hit);
}

int
unit_cmp(const void *a, const void *b)
{
	const Unit *x = a,
			   *y = b;

	if (x->maxub != y->maxub)
		return x->maxub > y->maxub ? -1 : 1;
	if (x->gid != y->gid)
		return x->gid < y->gid ? -1 : 1;
	return x->seg - y->seg;
}

static void rank_materialize_units(SiftRanker *r);

/* The units by descending bound, where a search that prunes by bound (or hands them out to workers) takes them */
void
rank_sort_units(SiftRanker *r)
{
	if (!r->units_built)
		rank_materialize_units(r);
	if (!r->by_maxub)
		qsort(r->unit, r->nunit, sizeof(Unit), unit_cmp);
	r->by_maxub = true;
}

#define RANK_BATCH_MAX_LEAVES	4
#define RANK_BATCH_MAX_UNITS	65536
#define RANK_SKEW				2.5f

/* The superblocks the leaf's terms have postings in, summed over its terms and segments: the units it can make, with overlaps counted twice */
static uint64
leaf_sbs(const SiftRanker *r, int leaf)
{
	uint64		n = 0;

	for (int s = 0; s < r->plan->nsegs; s++)
		if (r->seg[s].root)
			for (int j = 0; j < r->plan->leaves[leaf].nterms[s]; j++)
				n += r->seg[s].term[r->seg[s].first[leaf] + j].ngb;
	return n;
}

/* The largest bound of the heaviest leaf over that of the lightest: the leaves of a skewed query (a stop word and a rare one) are pruned best term by term */
static float4
leaf_skew(const SiftRanker *r)
{
	const SiftPlan *p = r->plan;
	float4		hi = 0,
				lo = INFINITY;

	for (int i = 0; i < p->nleaves; i++)
	{
		float4		gmax = 0;

		if (!p->leaves[i].scoring)
			continue;
		for (int s = 0; s < p->nsegs; s++)
			if (r->seg[s].root)
				gmax = Max(gmax, r->seg[s].lmax[i]);
		hi = Max(hi, gmax);
		lo = Min(lo, gmax);
	}
	return hi / Max(lo, 1e-6f);
}

/*
 * The walk a search takes over its units: without a LIMIT the threshold never rises, so ordering by bound prunes nothing and only makes
 * the cursors jump back; a root AND is aligned before it is decoded; a query of many, skewed or many-unit leaves is swept in order after
 * a seed; the rest (few balanced leaves, few units) takes the best units first, in batches that run in order.
 */
static SiftRankMode
rank_choose_mode_fast(const SiftRanker *r)
{
	const SiftPlan *p = r->plan;
	int			nscoring = 0,
				nrequired = 0;
	uint64		sum = 0,
				required_min = PG_UINT64_MAX;

#ifdef SIFT_TESTING
	if (sift_test_rank_mode >= 0)
		return (SiftRankMode) sift_test_rank_mode;
#endif
	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].scoring)
		{
			nscoring++;
			sum += leaf_sbs(r, i);
		}
	if (p->root->kind == EN_AND)
		for (int i = 0; i < p->root->nchild; i++)
			if (p->root->child[i]->kind == EN_LEAF && p->leaves[p->root->child[i]->leaf].scoring)
			{
				nrequired++;
				required_min = Min(required_min, leaf_sbs(r, p->root->child[i]->leaf));
			}
	if (r->k <= 0)
		return p->root->kind == EN_AND ? SIFT_RM_CONJUNCTIVE : SIFT_RM_MAXSCORE_SB;
	if (nrequired >= 2)
		return SIFT_RM_CONJUNCTIVE;
	if (nscoring > sift_limit(rank_batch_leaves, RANK_BATCH_MAX_LEAVES) ||
		(nrequired == 1 ? required_min : sum) > Min((uint64) sift_limit(rank_batch_units, RANK_BATCH_MAX_UNITS), (uint64) work_mem * 1024 / sizeof(Unit) / 8) ||
		(nscoring >= 3 && leaf_skew(r) >= RANK_SKEW))
		return SIFT_RM_MAXSCORE_SB;
	return SIFT_RM_BATCH_BMW;
}

/* Per-term bound weights of a scoring leaf, and the largest ub of the leaf */
static void
term_bounds(SiftRanker *r, RankSeg *rs, int leaf)
{
	SiftPlan   *p = r->plan;

	for (int j = 0; j < p->leaves[leaf].nterms[rs->s]; j++)
	{
		RkTerm	   *t = &rs->term[rs->first[leaf] + j];
		t->gb = sift_post_bounds(t->pc, &t->ngb);
		if (!t->gb)
		{
			r->windowed = true;
#ifdef SIFT_TESTING
			sift_post_stats.rank_streams++;
#endif
		}
		uint8		top = t->ngb > 0 ? sift_post_max_bound(t->pc) : 0;

		if (t->gb && t->ngb >= SIFT_POST_WINDOW)
		{
			uint32		nwin = ((uint32) t->ngb + SIFT_POST_WINDOW - 1) / SIFT_POST_WINDOW;
			bool		varies = false;

			for (uint32 wi = 0; wi < nwin && !varies; wi++)
			{
				uint32		lo = wi * SIFT_POST_WINDOW,
							hi = Min(lo + SIFT_POST_WINDOW, (uint32) t->ngb);
				uint8		wm = 0;

				for (uint32 g = lo; g < hi; g++)
					wm = Max(wm, t->gb[g].bound);
				if (wm < top)
					varies = true;
			}
			if (varies)
			{
				t->win_max = MemoryContextAlloc(p->mcxt, nwin);	/* check-memory: allow 1 byte per 8-group window */
				t->nwin = nwin;
				for (uint32 wi = 0; wi < nwin; wi++)
				{
					uint32		lo = wi * SIFT_POST_WINDOW,
								hi = Min(lo + SIFT_POST_WINDOW, (uint32) t->ngb);
					uint8		wm = 0;

					for (uint32 g = lo; g < hi; g++)
						wm = Max(wm, t->gb[g].bound);
					t->win_max[wi] = wm;
				}
			}
		}
		t->ubw = sift_leaf_ub_weight(p, &p->leaves[leaf], rs->s, t->w);
		t->tub = t->ubw * (float4) top;
		rs->lmax[leaf] = Max(rs->lmax[leaf], t->tub);
	}
}

/*
 * Costed per segment by distinct superblocks: the candidate filter/bridge drives when its superblocks in the
 * segment are fewer than half of the query's distinct superblocks there (or empty, skipping the segment).
 */
static bool
cand_drives(const SiftPlan *p, const RankSeg *rs)
{
	const SiftSegHeaderData *h = p->seg[rs->s]->hdr;
	uint64		seg_sbs = h->sb_hi >= h->sb_lo ? (uint64) h->sb_hi - (uint64) h->sb_lo + 1 : 0;
	uint64		cand,
				driver = 0,
				req_min = PG_UINT64_MAX;
	bool		conj = p->root->kind == EN_AND;

	if (p->filter == NULL && p->bridge == NULL)
		return false;
	cand = cand_sb_count(p->filter, p->bridge, h->sb_lo, h->sb_hi);
	if (cand == 0)
		return true;
	for (int i = 0; i < p->nleaves; i++)
	{
		uint64		lsbs = 0;

		if (!p->leaves[i].scoring)
			continue;
		for (int j = 0; j < p->leaves[i].nterms[rs->s]; j++)
			lsbs += rs->term[rs->first[i] + j].ngb;
		lsbs = Min(lsbs, seg_sbs);
		driver = Min(driver + lsbs, seg_sbs);
		if (conj)
			for (int c = 0; c < p->root->nchild; c++)
				if (p->root->child[c]->kind == EN_LEAF && p->root->child[c]->leaf == i)
					req_min = Min(req_min, lsbs);
	}
	if (req_min < PG_UINT64_MAX)
		driver = req_min;
	return cand * 2 < driver;
}

static void
rank_phrase_cursors(SiftRanker *r, RankSeg *rs)
{
	SiftPlan   *p = r->plan;
	SegCurs		cs = {.ops = rs->cs.ops,.posting = rs->cs.posting};
	IterCurs   *ic = MemoryContextAlloc(p->mcxt, sizeof(IterCurs));

	cs.leafpc = MemoryContextAllocZero(p->mcxt, p->nleaves * sizeof(SiftPostingCursor **));
	*ic = (IterCurs) {.pos = r->phrpos,.leafpc = cs.leafpc};
	rs->phrase_score = MemoryContextAllocZero(p->mcxt, p->nphr * sizeof(sift_cur *));
	rs->phrase_group = MemoryContextAllocZero(p->mcxt, p->nphr * sizeof(sift_grp *));
	for (int i = 0; i < p->nphr; i++)
		if (p->leaves[p->phr[i].leaf[0]].optional == i)
			rs->phrase_score[i] = seg_cursor(p, rs->s, p->phr[i].node, &cs, ic, p->mcxt);
	rs->cs.ops = cs.ops;
	rs->cs.posting = cs.posting;
}

static void
rank_open_seg(SiftRanker *r, int s)
{
	SiftPlan   *p = r->plan;
	RankSeg    *rs = &r->seg[s];
	int			nterms = 0;
	IterCurs   *ic = NULL;

	rs->s = s;
	rs->last = -1;
	rs->has_live_bounds = sift_seg_has_live_bounds(p->seg[s]) || sift_deadkeys_has_bounds(p->seg[s]);
	rs->cs.leafpc = MemoryContextAllocZero(p->mcxt, Max(p->nleaves, 1) * sizeof(SiftPostingCursor **));
	rs->cs.leafor = MemoryContextAllocZero(p->mcxt, Max(p->nleaves, 1) * sizeof(sift_cur *));
	if (p->nphr > 0 && !p->segheap[s])
	{
		ic = MemoryContextAlloc(p->mcxt, sizeof(IterCurs));
		*ic = (IterCurs) {.pos = r->phrpos,.leafpc = rs->cs.leafpc};
	}
	rs->root = seg_rank_cursor(p, s, &rs->cs, ic, p->mcxt);
	if (rs->root == NULL)
		return;
	if (ic && p->rescore)
		rank_phrase_cursors(r, rs);
	if (sift_cur_or_kids(rs->root, &rs->nug) != NULL)
		rs->ug = MemoryContextAllocZero(p->mcxt, rs->nug * sizeof(sift_grp *));
	else
		rs->nug = 0;
	rs->lmax = MemoryContextAllocZero(p->mcxt, Max(p->nleaves, 1) * sizeof(float4));
	rs->first = MemoryContextAlloc(p->mcxt, Max(p->nleaves, 1) * sizeof(int));
	for (int i = 0; i < p->nleaves; i++)
	{
		rs->first[i] = nterms;
		nterms += p->leaves[i].scoring ? p->leaves[i].nterms[s] : 0;
	}
	rs->nterm = nterms;
	rs->term = MemoryContextAllocZero(p->mcxt, Max(nterms, 1) * sizeof(RkTerm));
	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].scoring)
		{
			for (int j = 0; j < p->leaves[i].nterms[s]; j++)
			{
				const LeafTerm *lt = &p->leaves[i].terms[s][j];
				RkTerm	   *t = &rs->term[rs->first[i] + j];

				t->pc = rs->cs.leafpc[i][j];
				t->w = lt->w;
				t->post_off = (lt->info.flags & SIFT_TERM_INLINE) ? UINT64_MAX : lt->info.post_off;
			}
			term_bounds(r, rs, i);
		}
	rs->inverted = cand_drives(p, rs);
#ifdef SIFT_TESTING
	sift_rank_stats.inverted_segs += rs->inverted;
#endif
	if (rs->nug > 0)
	{
		int			nk;
		sift_cur  **kid = sift_cur_or_kids(rs->root, &nk);

		rs->kidleaf = MemoryContextAlloc(p->mcxt, rs->nug * sizeof(int));
		rs->kidskip = MemoryContextAllocZero(p->mcxt, rs->nug * sizeof(bool));
		LeafCur    *lcs = palloc(Max(p->nleaves, 1) * sizeof(LeafCur));
		int			nlc = 0;

		for (int i = 0; i < p->nleaves; i++)
		{
			const EvalLeaf *l = &p->leaves[i];
			sift_cur   *lc = rs->cs.leafor[i] ? rs->cs.leafor[i] :
			l->scoring && l->nterms[s] == 1 ? sift_post_cursor(rs->cs.leafpc[i][0]) : NULL;

			if (lc != NULL)
				lcs[nlc++] = (LeafCur) {lc, i};
		}
		if (nlc > LEAF_MAP_SCAN && nk > LEAF_MAP_SCAN)
			qsort(lcs, nlc, sizeof(LeafCur), leafcur_cmp);
		for (int k = 0; k < nk; k++)
		{
			int			lo = 0,
						hi = nlc;

			rs->kidleaf[k] = -1;
			if (nlc <= LEAF_MAP_SCAN || nk <= LEAF_MAP_SCAN)
			{
				for (int i = 0; i < nlc; i++)
					if (lcs[i].cur == kid[k])
						rs->kidleaf[k] = lcs[i].leaf;
				continue;
			}
			SIFT_BISECT(int, mid, lo, hi, (uintptr_t) lcs[mid].cur <= (uintptr_t) kid[k]);
			if (lo > 0 && lcs[lo - 1].cur == kid[k])
				rs->kidleaf[k] = lcs[lo - 1].leaf;
		}
		pfree(lcs);
		rs->leaf_kid = MemoryContextAllocZero(p->mcxt, Max(p->nleaves, 1) * sizeof(bool));
		rs->ordpos = MemoryContextAlloc(p->mcxt, Max(p->nleaves, 1) * sizeof(int));
		for (int i = 0; i < p->nleaves; i++)
			rs->ordpos[i] = -1;
		for (int k = 0; k < nk; k++)
			if (rs->kidleaf[k] >= 0)
				rs->leaf_kid[rs->kidleaf[k]] = true;
	}
}

/* Every unit of every segment, ascending (segment, gid): what a search that orders or hands out its units walks; a streamed one makes them as it goes (rank_stream.c) */
static void
rank_materialize_units(SiftRanker *r)
{
	SiftPlan   *p = r->plan;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift bounds");
	int64		cap = 0;

	for (int s = 0; s < p->nsegs; s++)
	{
		RankSeg    *rs = &r->seg[s];

		if (rs->root == NULL)
			continue;
		rs->lub = MemoryContextAllocZero(cx, Max(p->nleaves, 1) * sizeof(LeafUB));
		for (int i = 0; i < p->nleaves && !rs->inverted; i++)
			if (p->leaves[i].scoring)
			{
				CHECK_FOR_INTERRUPTS();
				leaf_bounds(p, rs, i, cx);
			}
		seg_units(r, rs, &r->unit, &r->nunit, &cap);
		sift_sr_release(&p->seg[s]->sr);
	}
	MemoryContextDelete(cx);
	r->units_built = true;
}

/* The segments' terms and bounds, and the walk over their units: made again once the plan is widened */
static void
rank_open(SiftRanker *r)
{
	SiftPlan   *plan = r->plan;

	memset(r->seg, 0, Max(plan->nsegs, 1) * sizeof(RankSeg));
	r->unit = NULL;
	r->nunit = 0;
	r->units_built = false;
	r->by_maxub = false;
	r->windowed = false;
	sift_plan_prefetch_blobs(plan);
	for (int s = 0; s < plan->nsegs; s++)
	{
		CHECK_FOR_INTERRUPTS();
		rank_open_seg(r, s);
		sift_sr_release(&plan->seg[s]->sr);
	}
	r->mode = rank_choose_mode_fast(r);
}

void
rank_widen(SiftRanker *r, float4 theta)
{
	sift_plan_widen(r->plan, theta);
	r->deferred = !sift_plan_tail_settled(r->plan, -INFINITY);
	rank_open(r);
}

SiftRanker *
sift_rank_begin(SiftPlan *plan, int64 k, SiftVerifyFn verify, void *arg)
{
	SiftRanker *r = MemoryContextAllocZero(plan->mcxt, sizeof(SiftRanker));

	Assert(plan->scoring);
	r->verify_seg = -1;
	r->plan = plan;
	r->floor = -INFINITY;
	r->verify = verify;
	r->arg = arg;
	r->k = k;
	r->tmpcx = sift_mem_allocset_create(plan->mcxt, "sift candidate");
	r->wk = MemoryContextAllocAligned(plan->mcxt, sizeof(RankWork), SIFT_SIMD_ALIGN, MCXT_ALLOC_ZERO);
	for (int f = 0; f < plan->nfields; f++)
		if (plan->scoring && (plan->fmask >> f & 1))
			r->wk->fknorm[f] = MemoryContextAllocAligned(plan->mcxt, sizeof(float4) * BLK_SLOTS, SIFT_SIMD_ALIGN, 0);
	r->leafub = MemoryContextAllocZero(plan->mcxt, Max(plan->nleaves, 1) * sizeof(float4));
	r->ord = MemoryContextAllocZero(plan->mcxt, Max(plan->nleaves, 1) * sizeof(int));
	r->rest = MemoryContextAllocZero(plan->mcxt, Max(plan->nleaves, 1) * sizeof(double));
	r->seg = MemoryContextAllocZero(plan->mcxt, Max(plan->nsegs, 1) * sizeof(RankSeg));
	if (plan->nphr > 0)
		r->phrpos = posctx_create(plan);
	if (plan->complement)
	{
		sift_plan_widen(plan, -INFINITY);
		if (!plan->score_root)
			return r;
	}
	else if (!sift_plan_warm_begin(plan, k) && (k <= 0 || sift_plan_tail_doomed(plan)))
		sift_plan_widen(plan, -INFINITY);
	r->deferred = !sift_plan_tail_settled(plan, -INFINITY);
	rank_open(r);
	return r;
}

void
sift_rank_parallel(SiftRanker *r, SiftPar *par)
{
	Assert(r->k > 0);
	if (r->plan->complement)
	{
		r->par = par;
		sift_par_attach(par);
		if (sift_par_units_claim(par))
			sift_par_units_publish(par, 0);
		else
			(void) sift_par_units_attach(par, &r->nunit);
		return;
	}
	if (r->deferred)
		rank_widen(r, -INFINITY);
	r->par = par;
	sift_par_attach(par);
	if (r->windowed || (r->plan->nsegs > 0 && r->plan->seg[0]->hdr != NULL &&
						r->plan->seg[0]->entry.format >= SIFT_SEGFMT_F21))
	{
		r->par_seg = true;
		return;
	}
	if (sift_par_units_claim(par))
	{
		rank_materialize_units(r);
		if (r->nunit > 1)
			qsort(r->unit, r->nunit, sizeof(Unit), unit_cmp);
		sift_par_units_publish(par, r->nunit);
	}
	else
	{
		r->unit = sift_par_units_attach(par, &r->nunit);
		r->units_built = true;
	}
	r->by_maxub = true;
}
