/*
 * bm25/rank/stream.c - the units of a MaxScore or conjunctive search, made one at a time in ascending (segment, gid) order.
 *
 * No list of units is kept and no list of a leaf's superblocks is merged: a cursor per scoring leaf walks the bounds its terms already have
 * in memory or in a posting window, and a unit is made from the cursors that stand on its superblock. The leaves with the smallest bounds are the non-essential
 * ones while their sum cannot reach theta: no superblock is a unit for them alone, and they are only looked at in a superblock an essential
 * leaf has, after the essential bounds alone left it worth a look.
 */
#include "bm25/rank/int.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "core/steps.h"

/* A walk in ascending gid over the superblocks one scoring leaf has postings in, in one segment */
typedef struct SiftLeafBoundCur
{
	int			leaf;
	float4		lmax;			/* the largest ub of the leaf in the segment */
	int			nterms;
	const RkTerm *terms;
	int		   *tpos;			/* [nterms] the next entry of each term's bounds */
	GidEnt	   *theap;			/* the terms that are not done, by the gid at their position */
	int			nth;
	int		   *stk;			/* [nterms] scratch of lbcur_ub */
	int		   *hit;			/* [nterms] ditto */
	uint32		cur_gid;		/* the smallest gid at the terms' positions, UINT32_MAX when they are all done */
} SiftLeafBoundCur;

struct UnitStream
{
	SiftRanker *r;
	RankSeg    *rs;
	const Unit *seed;			/* the units ranked already, ascending by (segment, gid): the walk leaves them out */
	int			nseed;
	int			seed_i;			/* the first seed the walk has not passed */
	int			ncur;			/* cursors of the scoring leaves that have terms in the segment, by ascending lmax */
	SiftLeafBoundCur *cur;
	int			pivot;			/* the cursors below it are non-essential (a union search): the leaves below it cannot lift a document over theta */
	double		below;			/* the sum of their lmax */
	GidEnt	   *eheap;			/* the essential cursors by the gid they stand on, as of their last move */
	int			neh;
	int		   *stk;			/* [ncur] scratch of the heap walks */
	int		   *hit;			/* [ncur] the essential cursors on the superblock being made */
	int			nreq;			/* a conjunctive search is driven by the leaves its root AND requires: their cursors */
	SiftLeafBoundCur **req;
	bool		exhausted;
	bool		dead;			/* a required leaf has no term in the segment: no unit */
	float4		seg_ub;			/* the sum of the leaves' lmax */
	double		seg_ub_d;		/* exact double sum of the leaves' lmax */
	uint32		sb_lo;			/* inclusive superblock lower bound (0 = start) */
	uint32		sb_hi;			/* inclusive superblock upper bound (UINT32_MAX = all) */
	SiftCandIter cand;			/* an inverted segment: ascending candidate superblocks of filter/bridge */
	const float4 **ubp;			/* [leaf] scratch: the bounds of the unit being made, NULL for no posting */
	float4	  (*ubuf)[SIFT_BLKS_PER_SB];
};

/* The first entry at or after pos whose gid is not below target: a gallop, then a bisection of the last step */
static int
gb_lower(const RkTerm *t, int pos, uint32 target)
{
	const SiftGroupBounds *gb = t->gb;
	int			n = t->ngb;
	int			lo = pos,
				hi,
				step = 1;

	if (!gb)
		return sift_post_window_seek(t->pc, pos, target);
	if (pos >= n || gb[pos].gid >= target)
		return pos;
	while (lo + step < n && gb[lo + step].gid < target)
	{
		lo += step;
		step *= 2;
	}
	hi = Min(lo + step, n);
	while (lo + 1 < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (gb[mid].gid < target)
			lo = mid;
		else
			hi = mid;
	}
	return hi;
}

/* The terms are walked through a heap: a leaf of thousands of terms (a pattern) costs the terms that move, not all of them, in a superblock */
static void
lbcur_settle(SiftLeafBoundCur *c, uint32 start)
{
	c->nth = 0;
	for (int i = 0; i < c->nterms; i++)
	{
		const RkTerm *t = &c->terms[i];
		int			pos = c->tpos[i] = start ? gb_lower(t, 0, start) : 0;

		if (pos < t->ngb)
			c->theap[c->nth++] = (GidEnt) {rank_group_bound(t, pos)->gid, i};
	}
	gidheap_build(c->theap, c->nth);
	c->cur_gid = c->nth > 0 ? c->theap[0].gid : UINT32_MAX;
}

static void
lbcur_advance_to(SiftLeafBoundCur *c, uint32 target)
{
	while (c->nth > 0 && c->theap[0].gid < target)
	{
		int			i = c->theap[0].idx;

		c->tpos[i] = gb_lower(&c->terms[i], c->tpos[i], target);
		gidheap_top_to(c->theap, &c->nth, c->tpos[i] < c->terms[i].ngb ?
					   rank_group_bound(&c->terms[i], c->tpos[i])->gid : UINT32_MAX);
	}
	c->cur_gid = c->nth > 0 ? c->theap[0].gid : UINT32_MAX;
}

/* The leaf's bounds in superblock gid, which the cursor stands on: the max over its terms there, as leaf_bounds merges them */
static void
lbcur_ub(SiftSegment *seg, bool has_live_bounds, SiftLeafBoundCur *c, uint32 gid, float4 *ub)
{
	int			nhit;

	memset(ub, 0, SIFT_BLKS_PER_SB * sizeof(float4));
	if (c->nterms == 1)
	{
		const RkTerm *t = &c->terms[0];
		const SiftGroupBounds *b = rank_group_bound(t, c->tpos[0]);
		uint8		eff[SIFT_BLKS_PER_SB];
		const uint8 *bb = term_blk_bounds(seg, has_live_bounds, t->post_off, gid, b->blk_bound, eff);

		sift_kern->ub_accum(ub, bb, t->ubw, SIFT_BLKS_PER_SB);
		return;
	}
	nhit = gidheap_at(c->theap, c->nth, gid, c->stk, c->hit);
	for (int h = 0; h < nhit; h++)
	{
		const RkTerm *t = &c->terms[c->hit[h]];
		const SiftGroupBounds *b = rank_group_bound(t, c->tpos[c->hit[h]]);
		float4		v[SIFT_BLKS_PER_SB] = {0};
		uint8		eff[SIFT_BLKS_PER_SB];
		const uint8 *bb = term_blk_bounds(seg, has_live_bounds, t->post_off, gid, b->blk_bound, eff);

		sift_kern->ub_accum(v, bb, t->ubw, SIFT_BLKS_PER_SB);
		for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
			ub[k] = Max(ub[k], v[k]);
	}
}

static inline uint8
max_blk_bound(const uint8 blk[SIFT_BLKS_PER_SB])
{
	uint8		mb = 0;

	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		mb = Max(mb, blk[b]);
	return mb;
}

static float4
ub_max(const float4 *ub)
{
	float4		m = 0;

	for (int k = 0; k < SIFT_BLKS_PER_SB; k++)
		m = Max(m, ub[k]);
	return m;
}

static bool
leaf_required(const SiftPlan *p, int leaf)
{
	if (p->root->kind != EN_AND)
		return false;
	for (int i = 0; i < p->root->nchild; i++)
		if (p->root->child[i]->kind == EN_LEAF && p->root->child[i]->leaf == leaf)
			return true;
	return false;
}

static int
lbcur_cmp(const void *a, const void *b)
{
	const SiftLeafBoundCur *x = a,
			   *y = b;

	if (x->lmax != y->lmax)
		return x->lmax < y->lmax ? -1 : 1;
	return x->leaf - y->leaf;
}

static UnitStream *
stream_make(SiftRanker *r, int s)
{
	SiftPlan   *p = r->plan;
	RankSeg    *rs = &r->seg[s];
	MemoryContext cx = p->mcxt;
	UnitStream *st = MemoryContextAllocZero(cx, sizeof(UnitStream));
	int			nleaves = Max(p->nleaves, 1);

	st->r = r;
	st->rs = rs;
	st->cur = MemoryContextAllocZero(cx, nleaves * sizeof(SiftLeafBoundCur));
	st->req = MemoryContextAllocZero(cx, nleaves * sizeof(SiftLeafBoundCur *));
	st->ubp = MemoryContextAllocZero(cx, nleaves * sizeof(float4 *));
	st->ubuf = MemoryContextAllocZero(cx, nleaves * sizeof(*st->ubuf));
	st->eheap = MemoryContextAllocZero(cx, nleaves * sizeof(GidEnt));
	st->stk = MemoryContextAllocZero(cx, nleaves * sizeof(int));
	st->hit = MemoryContextAllocZero(cx, nleaves * sizeof(int));
	for (int i = 0; i < p->nleaves; i++)
	{
		SiftLeafBoundCur *c;

		if (!p->leaves[i].scoring)
			continue;
		st->seg_ub += rs->lmax[i];
		st->seg_ub_d += (double) rs->lmax[i];
		if (p->leaves[i].nterms[s] == 0)
		{
			st->dead |= r->mode == SIFT_RM_CONJUNCTIVE && leaf_required(p, i);
			continue;
		}
		c = &st->cur[st->ncur++];
		*c = (SiftLeafBoundCur) {.leaf = i,.lmax = rs->lmax[i],.nterms = p->leaves[i].nterms[s],.terms = rs->term + rs->first[i]};
		c->tpos = MemoryContextAllocZero(cx, c->nterms * sizeof(int));
		c->theap = MemoryContextAllocZero(cx, c->nterms * sizeof(GidEnt));
		c->stk = MemoryContextAllocZero(cx, c->nterms * sizeof(int));
		c->hit = MemoryContextAllocZero(cx, c->nterms * sizeof(int));
	}
	if (st->ncur > 16)
		qsort(st->cur, st->ncur, sizeof(SiftLeafBoundCur), lbcur_cmp);
	else
		for (int i = 1; i < st->ncur; i++)
		{
			SiftLeafBoundCur tmp = st->cur[i];
			int			j = i;

			for (; j > 0 && st->cur[j - 1].lmax > tmp.lmax; j--)
				st->cur[j] = st->cur[j - 1];
			st->cur[j] = tmp;
		}
	if (r->mode == SIFT_RM_CONJUNCTIVE)
		for (int k = 0; k < st->ncur; k++)
			if (leaf_required(p, st->cur[k].leaf))
				st->req[st->nreq++] = &st->cur[k];
	rs->stream = st;
	return st;
}

static UnitStream *
seg_stream(SiftRanker *r, int s)
{
	return r->seg[s].stream ? r->seg[s].stream : stream_make(r, s);
}

/* The unit of superblock gid of the segment from the terms' own lists, for a unit that is not met in the walk (a seed) */
static bool
unit_at(UnitStream *st, uint32 gid, Unit *u)
{
	const SiftPlan *p = st->r->plan;

	for (int i = 0; i < p->nleaves; i++)
		st->ubp[i] = p->leaves[i].scoring && leaf_bound_at(p, st->rs, i, gid, st->ubuf[i]) ? st->ubuf[i] : NULL;
	return unit_make(st->r, st->rs->s, gid, st->ubp, u);
}

/* The leaf with the largest bound in some segment that is not in top[0 .. n - 1], -1 for none */
static int
seed_leaf(const SiftRanker *r, const int *top, int n)
{
	const SiftPlan *p = r->plan;
	int			best = -1;
	float4		bestv = -1;

	for (int i = 0; i < p->nleaves; i++)
	{
		float4		v = -1;
		bool		taken = false;

		for (int k = 0; k < n; k++)
			taken |= top[k] == i;
		if (!p->leaves[i].scoring || taken)
			continue;
		for (int s = 0; s < p->nsegs; s++)
			if (r->seg[s].root)
				v = Max(v, r->seg[s].lmax[i]);
		if (v > bestv)
		{
			best = i;
			bestv = v;
		}
	}
	return best;
}

typedef struct SeedEnt
{
	float4		ub;
	uint32		seg;
	uint32		gid;
} SeedEnt;

static int
seed_cmp(const void *a, const void *b)
{
	const SeedEnt *x = a,
			   *y = b;

	if (x->seg != y->seg)
		return x->seg < y->seg ? -1 : 1;
	return x->gid < y->gid ? -1 : x->gid > y->gid;
}

static int
seed_worst(const SeedEnt *ent)
{
	int			w = 0;

	for (int i = 1; i < RANK_SEED; i++)
		if (ent[i].ub < ent[w].ub)
			w = i;
	return w;
}

static uint32 stream_aligned_gid(UnitStream *st, float4 theta);

#define SEED_CONJ_SAMPLES	256
#define RANK_STREAM_SEED_WINS	2

typedef struct WinSeed
{
	float4		ub;
	int			seg;
	uint32		wi;
	const RkTerm *t;
} WinSeed;

/* Sample aligned SBs of a conjunctive segment via monotonic cursor advance (no per-SB binary search across every term). */
static void
seed_conjunctive_seg(UnitStream *st, SeedEnt *ent, int *n, int *worst)
{
	SiftRanker *r = st->r;
	SiftPlan   *p = r->plan;
	int			s = st->rs->s;
	uint32		lo = UINT32_MAX,
				hi = 0,
				stride;
	int			probes = 0;

	if (st->dead)
		return;
	for (int k = 0; k < st->ncur; k++)
		lbcur_settle(&st->cur[k], 0);
	for (int k = 0; k < st->nreq; k++)
	{
		SiftLeafBoundCur *c = st->req[k];
		uint32		chi = 0;

		if (c->cur_gid == UINT32_MAX)
			return;
		lo = lo == UINT32_MAX ? c->cur_gid : Max(lo, c->cur_gid);
		for (int j = 0; j < c->nterms; j++)
			if (c->terms[j].ngb > 0)
				chi = Max(chi, c->terms[j].gb[c->terms[j].ngb - 1].gid);
		hi = k == 0 ? chi : Min(hi, chi);
	}
	if (lo > hi)
		return;
	stride = (hi - lo) / SEED_CONJ_SAMPLES + 1;
	while (probes < SEED_CONJ_SAMPLES)
	{
		uint32		gid = stream_aligned_gid(st, -INFINITY);
		Unit		u;

		if (gid == UINT32_MAX)
			break;
		memset(st->ubp, 0, Max(p->nleaves, 1) * sizeof(float4 *));
		for (int k = 0; k < st->ncur; k++)
		{
			SiftLeafBoundCur *c = &st->cur[k];

			lbcur_advance_to(c, gid);
			if (c->cur_gid == gid)
			{
				lbcur_ub(st->r->plan->seg[st->rs->s], st->rs->has_live_bounds, c, gid, st->ubuf[c->leaf]);
				st->ubp[c->leaf] = st->ubuf[c->leaf];
			}
		}
		if (unit_make(r, s, gid, st->ubp, &u))
		{
			SeedEnt		e = {u.maxub, (uint32) s, gid};

			if (*n < RANK_SEED)
				ent[(*n)++] = e;
			else if (e.ub > ent[*worst].ub)
				ent[*worst] = e;
			if (*n == RANK_SEED)
				*worst = seed_worst(ent);
		}
		probes++;
		if (gid > UINT32_MAX - stride)
			break;
		lbcur_advance_to(st->req[0], gid + stride);
	}
}

/*
 * The (up to RANK_SEED) units that the leaves with the largest bounds, three of them, have their best superblocks in, in ascending order; the
 * threshold is near its final value before the sweep, which then leaves them out. Their bound is that of the one leaf, which is all
 * that is read of the other leaves' lists.
 */
static inline void
seed_push(SeedEnt *ent, int *n, int *worst, SeedEnt e)
{
	if (*n < RANK_SEED)
		ent[(*n)++] = e;
	else if (e.ub > ent[*worst].ub)
		ent[*worst] = e;
	else
		return;
	if (*n == RANK_SEED)
		*worst = seed_worst(ent);
}

int
rank_seed_units(SiftRanker *r, Unit *seed)
{
	const SiftPlan *p = r->plan;
	SeedEnt		ent[RANK_SEED];
	WinSeed		wseed[RANK_STREAM_SEED_WINS];
	int			top[3],
				ntop = 0,
				nwseed = 0,
				n = 0,
				worst = 0,
				nseed = 0;

	while (ntop < 3 && (top[ntop] = seed_leaf(r, top, ntop)) >= 0)
		ntop++;
	for (int s = 0; s < p->nsegs; s++)
	{
		if (!r->seg[s].root)
			continue;
		if (r->seg[s].inverted)
		{
			const SiftSegHeaderData *h = p->seg[s]->hdr;
			UnitStream *st = seg_stream(r, s);
			uint64		ncand = cand_sb_count(p->filter, p->bridge, h->sb_lo, h->sb_hi);
			uint64		stride = ncand / SEED_CONJ_SAMPLES + 1;
			SiftCandIter ci;
			uint32		gid;
			uint64		idx = 0;

			if (ncand == 0 || st->dead)
				continue;
			cand_iter_init(&ci, p->filter, p->bridge, h->sb_lo, h->sb_hi);
			while ((gid = cand_iter_next(&ci)) != UINT32_MAX)
			{
				Unit		u;

				if ((idx++ % stride) != 0)
					continue;
				if (unit_at(st, gid, &u))
				{
					SeedEnt		e = {u.maxub, (uint32) s, gid};

					seed_push(ent, &n, &worst, e);
				}
			}
			continue;
		}
		if (r->mode == SIFT_RM_CONJUNCTIVE && !r->windowed)
		{
			UnitStream *st = seg_stream(r, s);

			if (st->nreq > 0)
			{
				seed_conjunctive_seg(st, ent, &n, &worst);
				continue;
			}
		}
		{
			SIFT_FIXED_WALK(top_w, (uint64) ntop);

			for (int k = 0; k < ntop; k++)
			{
				SIFT_WALK_STEP(top_w);
				for (int j = 0, leaf = top[k]; j < p->leaves[leaf].nterms[s]; j++)
				{
				const RkTerm *t = &r->seg[s].term[r->seg[s].first[leaf] + j];

				if (!t->gb)
				{
					uint32		nwin = sift_post_window_count(t->pc);

					for (uint32 wi = 0; wi < nwin; wi++)
					{
						int			wm = sift_post_window_max_bound(t->pc, wi);
						float4		ub;

						if (wm <= 0)
							continue;
						ub = t->ubw * (float4) wm;
						if (nwseed < RANK_STREAM_SEED_WINS)
							wseed[nwseed++] = (WinSeed) {ub, s, wi, t};
						else
						{
							int			w = 0;

							for (int q = 1; q < RANK_STREAM_SEED_WINS; q++)
								if (wseed[q].ub < wseed[w].ub ||
									(wseed[q].ub == wseed[w].ub &&
									 (wseed[q].seg > wseed[w].seg ||
									  (wseed[q].seg == wseed[w].seg && wseed[q].wi > wseed[w].wi))))
									w = q;
							if (ub > wseed[w].ub)
								wseed[w] = (WinSeed) {ub, s, wi, t};
						}
					}
					continue;
				}
				for (int g = 0; g < t->ngb; g++)
				{
					uint8		mb = t->gb[g].bound;
					uint8		eff[SIFT_BLKS_PER_SB];

					if (r->seg[s].has_live_bounds && t->post_off != UINT64_MAX &&
						apply_live_bounds(p->seg[s], t->post_off, t->gb[g].gid, t->gb[g].blk_bound, eff))
						mb = max_blk_bound(eff);
					SeedEnt		e = {t->ubw * (float4) mb, s, t->gb[g].gid};

					seed_push(ent, &n, &worst, e);
				}
				}
			}
		}
	}
	for (int q = 0; q < nwseed; q++)
	{
		const RkTerm *t = wseed[q].t;
		uint32		lo = wseed[q].wi * SIFT_POST_WINDOW,
					hi = Min(lo + SIFT_POST_WINDOW, (uint32) t->ngb);

		for (uint32 g = lo; g < hi; g++)
		{
			const SiftGroupBounds *b = rank_group_bound(t, g);
			uint8		mb = b->bound;
			uint8		eff[SIFT_BLKS_PER_SB];

			if (r->seg[wseed[q].seg].has_live_bounds && t->post_off != UINT64_MAX &&
				apply_live_bounds(p->seg[wseed[q].seg], t->post_off, b->gid, b->blk_bound, eff))
				mb = max_blk_bound(eff);
			SeedEnt		e = {t->ubw * (float4) mb, (uint32) wseed[q].seg, b->gid};

			seed_push(ent, &n, &worst, e);
		}
	}
	qsort(ent, n, sizeof(SeedEnt), seed_cmp);
	for (int i = 0; i < n; i++)
		if ((i == 0 || seed_cmp(&ent[i - 1], &ent[i]) != 0) && unit_at(seg_stream(r, ent[i].seg), ent[i].gid, &seed[nseed]))
			nseed++;
	return nseed;
}

/* The essential cursors, those from the pivot up, by the gid they stand on */
static void
ecur_build(UnitStream *st)
{
	st->neh = 0;
	for (int k = st->pivot; k < st->ncur; k++)
		if (st->cur[k].cur_gid != UINT32_MAX)
			st->eheap[st->neh++] = (GidEnt) {st->cur[k].cur_gid, k};
	gidheap_build(st->eheap, st->neh);
}

/* The smallest gid an essential cursor stands on: the keys that lag behind their cursor are refreshed from the top */
static uint32
ecur_min_gid(UnitStream *st)
{
	while (st->neh > 0 && st->eheap[0].gid != st->cur[st->eheap[0].idx].cur_gid)
		gidheap_top_to(st->eheap, &st->neh, st->cur[st->eheap[0].idx].cur_gid);
	return st->neh > 0 ? st->eheap[0].gid : UINT32_MAX;
}

/* Brings the essential cursors up to gid and lists in st->hit, by ascending position, the ones standing on it */
static int
ecur_on(UnitStream *st, uint32 gid)
{
	int			nhit;

	while (ecur_min_gid(st) < gid)
	{
		SiftLeafBoundCur *c = &st->cur[st->eheap[0].idx];

		lbcur_advance_to(c, gid);
		gidheap_top_to(st->eheap, &st->neh, c->cur_gid);
	}
	nhit = gidheap_at(st->eheap, st->neh, gid, st->stk, st->hit);
	qsort(st->hit, nhit, sizeof(int), sift_cmp_i32);
	return nhit;
}

UnitStream *
unit_stream_open_range(SiftRanker *r, int s, uint32 sb_lo, uint32 sb_hi, const Unit *seed, int nseed)
{
	UnitStream *st;

	if (r->seg[s].root == NULL)
		return NULL;
	st = seg_stream(r, s);
	st->seed = seed;
	st->nseed = nseed;
	st->seed_i = 0;
	st->sb_lo = sb_lo;
	st->sb_hi = sb_hi;
	st->exhausted = false;
	if (r->seg[s].inverted)
	{
		const SiftSegHeaderData *h = r->plan->seg[s]->hdr;

		cand_iter_init(&st->cand, r->plan->filter, r->plan->bridge, Max(sb_lo, h->sb_lo), Min(sb_hi, h->sb_hi));
	}
	else
		for (int k = 0; k < st->ncur; k++)
			lbcur_settle(&st->cur[k], sb_lo);
	st->pivot = 0;
	st->below = 0;
	ecur_build(st);
	return st->dead ? NULL : st;
}

UnitStream *
unit_stream_open(SiftRanker *r, int s, const Unit *seed, int nseed)
{
	return unit_stream_open_range(r, s, 0, UINT32_MAX, seed, nseed);
}

/* The walk takes the superblocks in ascending order, as the seeds are listed: the seeds before it are passed for good */
static bool
stream_seeded(UnitStream *st, uint32 gid)
{
	const Unit *seed = st->seed;
	int			s = st->rs->s;

	while (st->seed_i < st->nseed && (seed[st->seed_i].seg < s || (seed[st->seed_i].seg == s && seed[st->seed_i].gid < gid)))
		st->seed_i++;
	return st->seed_i < st->nseed && seed[st->seed_i].seg == s && seed[st->seed_i].gid == gid;
}

static inline int
term_win_max_bound(const RkTerm *t, uint32 wi)
{
	if (!t->gb)
		return sift_post_window_max_bound(t->pc, wi);
	return t->win_max && wi < t->nwin ? (int) t->win_max[wi] : -1;
}

/* Skip whole 8-group windows whose max_score_bound + other_max cannot exceed theta */
static int
term_skip_windows(const RkTerm *t, int pos, double other_max, double slack, float4 theta, uint64 *skipped)
{
	if (pos >= t->ngb || theta == -INFINITY)
		return pos;
	while (pos < t->ngb)
	{
		uint32		wi = (uint32) pos / SIFT_POST_WINDOW;
		int			wm = term_win_max_bound(t, wi);

		if (wm < 0)
			break;
		if ((other_max + (double) (t->ubw * (float4) wm)) * slack > (double) theta)
			break;
		pos = Min((int) ((wi + 1) * SIFT_POST_WINDOW), t->ngb);
		(*skipped)++;
	}
	return pos;
}

/* Advance the leaf's minimum-gid term(s) past 8-group windows that cannot reach theta */
static bool
lbcur_skip_windows(SiftLeafBoundCur *c, double other_max, double slack, float4 theta)
{
	uint64		skipped = 0;

	if (theta == -INFINITY || c->nth == 0)
		return false;
	while (c->nth > 0)
	{
		int			i = c->theap[0].idx;
		const RkTerm *t = &c->terms[i];
		int			npos = term_skip_windows(t, c->tpos[i], other_max, slack, theta, &skipped);

		if (npos == c->tpos[i])
			break;
		c->tpos[i] = npos;
		gidheap_top_to(c->theap, &c->nth, npos < t->ngb ? rank_group_bound(t, npos)->gid : UINT32_MAX);
	}
	if (skipped > 0)
	{
		c->cur_gid = c->nth > 0 ? c->theap[0].gid : UINT32_MAX;
#ifdef SIFT_TESTING
		sift_rank_stats.bmw_window_skips += skipped;
#endif
		return true;
	}
	return false;
}
/* The next superblock all the leaves a root AND requires have postings in, UINT32_MAX when there is none */
static uint32
stream_aligned_gid(UnitStream *st, float4 theta)
{
	double		slack = sum_ub_slack(st->r->plan->nleaves);

	for (;;)
	{
		uint32		gid = 0;
		bool		same = true;

		for (int k = 0; k < st->nreq; k++)
		{
			SiftLeafBoundCur *c = st->req[k];

			lbcur_skip_windows(c, st->seg_ub_d - (double) c->lmax, slack, theta);
			gid = Max(gid, c->cur_gid);
		}
		if (gid == UINT32_MAX)
			return gid;
		for (int k = 0; k < st->nreq; k++)
		{
			lbcur_advance_to(st->req[k], gid);
			same &= st->req[k]->cur_gid == gid;
		}
		if (same)
			return gid;
	}
}

/* Moves the essential cursors that stand on gid or before it past it */
static void
ecur_past(UnitStream *st, uint32 gid)
{
	while (ecur_min_gid(st) <= gid)
	{
		SiftLeafBoundCur *c = &st->cur[st->eheap[0].idx];

		lbcur_advance_to(c, gid + 1);
		gidheap_top_to(st->eheap, &st->neh, c->cur_gid);
	}
}

/*
 * The first leaf (cursors are by ascending lmax) whose bound, with those below it, can lift a document over theta, and the smallest gid
 * those from it up have postings in: the superblocks only the leaves below it have are no unit. The last leaf is always essential. The
 * threshold only rises, so the pivot only moves up, and the cursors that fell below it are no longer looked at but where a unit needs them.
 */
static uint32
stream_union_gid(UnitStream *st, float4 theta)
{
	int			pivot = st->pivot;

	double		slack = sum_ub_slack(st->r->plan->nleaves);

	SIFT_INVARIANT(pivot == 0 || st->below * slack <= theta, "sift: the threshold of a search fell from %g to %g", st->below, theta);
	while (pivot < st->ncur - 1 && (st->below + st->cur[pivot].lmax) * slack <= theta)
		st->below += st->cur[pivot++].lmax;
	if (pivot != st->pivot)
	{
		st->pivot = pivot;
		ecur_build(st);
	}
	for (;;)
	{
		uint32		gid = ecur_min_gid(st);
		SiftLeafBoundCur *c;

		if (gid == UINT32_MAX)
			return UINT32_MAX;
		c = &st->cur[st->eheap[0].idx];
		if (!lbcur_skip_windows(c, st->seg_ub_d - (double) c->lmax, slack, theta))
			return gid;
		gidheap_top_to(st->eheap, &st->neh, c->cur_gid);
	}
}

/* The unit of superblock gid, false when no unit is worth ranking; the leaves below the pivot are looked at only if the others do not rule it out */
static bool
stream_unit(UnitStream *st, uint32 gid, float4 theta, Unit *u)
{
	SiftPlan   *p = st->r->plan;
	int			pivot = st->pivot,
				non = ecur_on(st, gid);
	double		ub = st->below;

	memset(st->ubp, 0, Max(p->nleaves, 1) * sizeof(float4 *));
	for (int h = 0; h < non; h++)
	{
		SiftLeafBoundCur *c = &st->cur[st->hit[h]];

		if (c->cur_gid != gid)
			continue;
		lbcur_ub(st->r->plan->seg[st->rs->s], st->rs->has_live_bounds, c, gid, st->ubuf[c->leaf]);
		st->ubp[c->leaf] = st->ubuf[c->leaf];
		ub += ub_max(st->ubuf[c->leaf]);
	}
	if (pivot > 0 && !(ub * sum_ub_slack(p->nleaves) > theta))
		return false;
	for (int k = 0; k < pivot; k++)
	{
		SiftLeafBoundCur *c = &st->cur[k];

		lbcur_advance_to(c, gid);
		if (c->cur_gid != gid)
			continue;
		lbcur_ub(st->r->plan->seg[st->rs->s], st->rs->has_live_bounds, c, gid, st->ubuf[c->leaf]);
		st->ubp[c->leaf] = st->ubuf[c->leaf];
	}
	return unit_make(st->r, st->rs->s, gid, st->ubp, u);
}

/* The next unit of the segment whose bound is above theta, in ascending gid; false at the end of the segment or sb_hi */
bool
unit_stream_next_theta(UnitStream *st, float4 theta, Unit *u)
{
	SiftRanker *r = st->r;
	RankSeg    *rs = st->rs;

	for (;;)
	{
		uint32		gid;
		bool		made = false;

		CHECK_FOR_INTERRUPTS();
		if (st->exhausted || !(st->seg_ub > theta))
			return false;
		if (rs->inverted)
			gid = cand_iter_next(&st->cand);
		else if (st->nreq > 0)
			gid = stream_aligned_gid(st, theta);
		else
			gid = stream_union_gid(st, theta);
		if (gid == UINT32_MAX || gid > st->sb_hi)
			return false;
		if (!stream_seeded(st, gid))
			made = rs->inverted ? unit_at(st, gid, u) : stream_unit(st, gid, theta, u);
		if (gid == st->sb_hi)
			st->exhausted = true;
		else if (!rs->inverted)
			ecur_past(st, gid);
		if (made && !(u->maxub > theta))
		{
			r->plan->stats.blocks_skipped += u->nblk;
			made = false;
		}
		if (made)
			return true;
	}
}

int
unit_stream_batch(UnitStream *st, const SiftTopK *tk, Unit *batch, int size)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, unit_stream_batch_visits, count));
	int			n = 0;
	Unit		u;
	float4		theta = sift_kern_topk_theta(tk);

	while (n < size && unit_stream_next_theta(st, theta, &u))
	{
		int			j = n++;

		for (; j > 0 && unit_cmp(&u, &batch[j - 1]) < 0; j--)
			batch[j] = batch[j - 1];
		batch[j] = u;
	}
	return n;
}

/*
 * Parallel ranked task decomposition: assigns 1 task per segment when there are
 * enough segments to keep every worker busy, else splits each segment's superblock span into
 * uniform chunks so large single-segment indexes also parallelize without serial Unit[] materialization.
 */
int64
rank_par_seg_plan(const SiftRanker *r, int *out_nchunks)
{
	int			nsegs = r->plan->nsegs,
				nplanned = r->par ? r->par->sh->nplanned : 1,
				nchunks = 1;

	if (nsegs <= 0)
	{
		*out_nchunks = 1;
		return 0;
	}
	if (nsegs < 4 * nplanned)
		nchunks = Max(1, Min(16, (4 * nplanned + nsegs - 1) / nsegs));
	*out_nchunks = nchunks;
	return (int64) nsegs * nchunks;
}

void
rank_par_seg_bounds(const SiftRanker *r, int nchunks, int64 task, int *seg, uint32 *sb_lo, uint32 *sb_hi)
{
	int			s = (int) (task / nchunks),
				c = (int) (task % nchunks);
	const SiftSegHeaderData *h = r->plan->seg[s]->hdr;
	uint64		span = (uint64) h->sb_hi - (uint64) h->sb_lo + 1,
				width = r->windowed ? SIFT_POST_WINDOW : 1,
				windows = (span + width - 1) / width,
				lo = h->sb_lo + windows * c / nchunks * width,
				hi = h->sb_lo + Min(span, windows * (c + 1) / nchunks * width);

	*seg = s;
	if (lo >= hi)
	{
		*sb_lo = 1;
		*sb_hi = 0;				/* empty slice */
		return;
	}
	*sb_lo = (uint32) lo;
	*sb_hi = (uint32) (hi - 1);
}

void
rank_par_seg_run(SiftRanker *r, SiftTopK *tk, int nchunks, int64 task)
{
	int			s;
	uint32		sb_lo, sb_hi;
	UnitStream *st;
	Unit		u;

	rank_par_seg_bounds(r, nchunks, task, &s, &sb_lo, &sb_hi);
	if (sb_lo > sb_hi)
		return;
	st = unit_stream_open_range(r, s, sb_lo, sb_hi, NULL, 0);
	while (st && unit_stream_next_theta(st, rank_theta(r, tk), &u))
		rank_unit(r, &u, tk);
}
