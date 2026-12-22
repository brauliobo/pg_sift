/*
 * bm25/rank/rank.c - the ranked search: term cursors, block bounds, accumulation and scoring of a block.
 */
#include "bm25/rank/int.h"
#include "bm25/deadkeys.h"

#ifdef SIFT_TESTING
bool		sift_test_block_tf_check = true;
#endif

/* A term that scores this many blocks of a group on their own decodes the rest of the group together */
#define BLK_TF_LAZY_MAX		3

/*
 * Best-first search over (segment, SB) units ordered by their score upper
 * bound, then over the 16-page scoring blocks of a unit. A unit or block is
 * dropped once its bound is not above theta (the worst kept score, so equal
 * scores still compete on ctid). Candidates are scored exactly, verified by
 * the caller and only then enter the top-k; the sums follow the leaf order of
 * the bound query, as the reference does.
 */
void
seg_rewind(RankSeg *rs)
{
	ListCell   *lc;

	foreach(lc, rs->cs.posting)
		sift_post_rewind(lfirst(lc));
	rs->epoch++;
}


void
sift_rank_end(SiftRanker *r)
{
	hot_forget(r);
	rank_spill_end(r);
	for (int s = 0; s < r->plan->nsegs; s++)
		sift_sr_release(&r->plan->seg[s]->sr);
	MemoryContextDelete(r->tmpcx);
}

void sift_rank_ties(SiftRanker *r) { Assert(r->k > 0 && !r->searched); r->ties = true; }
bool sift_rank_tied(const SiftRanker *r) { return r->ties; }
void sift_rank_group_floor(SiftRanker *r, float4 *cell) { Assert(!r->searched); r->group_floor = cell; }

/* Fills the dense offset masks of the term's pages in block b; false when it has none */
static bool
term_mask(const sift_grp *g, int b, BlockMask out)
{
	uint64		pm = g->pages[b / 4] >> ((b % 4) * 16) & 0xffff;
	uint32		idx = 0;

	if (!pm)
		return false;
	for (int wd = 0; wd < b / 4; wd++)
		idx += pg_popcount64(g->pages[wd]);
	idx += pg_popcount64(g->pages[b / 4] & ((UINT64CONST(1) << ((b % 4) * 16)) - 1));
	memset(out, 0, sizeof(BlockMask));
	for (; pm; pm &= pm - 1, idx++)
		memcpy(out[pg_rightmost_one_pos64(pm)], g->off + (size_t) idx * g->w, g->w);
	return true;
}

/*
 * A row that only the last leaves of ord have scores at most their bounds' sum, which prune_leaves would take it out for at the first step
 * where that sum cannot reach theta: the kids that are those leaves add no candidates (leaf_accum gives the leaves that stay their rows)
 */
static void
kids_skip(RankSeg *rs, float4 theta, int n, const int *ord, const double *rest,
		  const float4 *ub, bool have_ug)
{
	float4		margin = sum_margin(n, theta);
	int			m = n;

	/* a leaf that is not a kid of the root (inside an AND NOT, say) may score rows its candidates do not have: its bound would have to join the sum */
	for (int k = 0; k < n; k++)
		if (!rs->leaf_kid[ord[k]])
			theta = -INFINITY;
	for (int k = 0; k < n; k++)
		rs->ordpos[ord[k]] = have_ug ? -(k + 2) : k;
	if (have_ug)
		for (int i = 0; i < rs->nug; i++)
		{
			int			leaf = rs->kidleaf[i];

			if (leaf >= 0 && rs->ug[i] != NULL && rs->ordpos[leaf] <= -2)
				rs->ordpos[leaf] = -(rs->ordpos[leaf] + 2);
		}
	if (theta > -INFINITY && n > 1)
	{
		double		missing = 0;

		for (int k = 1; k < n; k++)
		{
			if (have_ug && rs->ordpos[ord[k - 1]] < 0)
				missing += ub[ord[k - 1]];
			if (rest[k - 1] + missing + margin <= theta)
			{
				m = k;
				break;
			}
		}
	}
	for (int i = 0; i < rs->nug; i++)
		rs->kidskip[i] = m < n && rs->kidleaf[i] >= 0 && !(rs->ordpos[rs->kidleaf[i]] >= 0 && rs->ordpos[rs->kidleaf[i]] < m);
	for (int k = 0; k < n; k++)
		rs->ordpos[ord[k]] = -1;
}

/* the union of the groups the kids of an OR root have in block b, on the pages of live */
static void
kids_mask(const RankSeg *rs, int b, uint32 live, RankWork *wk)
{
	memset(wk->res, 0, sizeof(BlockMask));
	for (int i = 0; i < rs->nug; i++)
	{
		const sift_grp *g = rs->ug[i];
		uint32		pm,
					idx = 0;

		if (g == NULL || rs->kidskip[i] || !(pm = g->pages[b / 4] >> ((b % 4) * 16) & 0xffff))
			continue;
		for (int wd = 0; wd < b / 4; wd++)
			idx += pg_popcount64(g->pages[wd]);
		idx += pg_popcount64(g->pages[b / 4] & ((UINT64CONST(1) << ((b % 4) * 16)) - 1));
		for (; pm; pm &= pm - 1, idx++)
		{
			int			pg = pg_rightmost_one_pos32(pm);
			const uint8 *row = g->off + (size_t) idx * g->w;

			if (!(live >> pg & 1))
				continue;
			if (g->w < 8)
			{
				uint64		v = 0;

				memcpy(&v, row, g->w);
				wk->res[pg][0] |= v;
			}
			else
				for (uint32 o = 0; o < g->w; o += 8)
				{
					uint64		v;

					memcpy(&v, row + o, 8);
					wk->res[pg][o / 8] |= v;
				}
		}
	}
}

/* The rank each block of the term's group starts at, and whether the group has a tf stream at all */
static void
term_bases(RkTerm *t)
{
	const sift_grp *g = t->g;
	const uint8 *off = g->off;
	uint32		n = 0;

	t->based = true;
	t->tf_whole = false;
	t->nblk_tf = 0;
	t->all_tf1 = sift_post_group_all_tf1(t->gc);
	if (t->all_tf1 && !sift_post_has_bmw128(t->gc))
		return;
	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
	{
		size_t		len = (size_t) pg_popcount64((g->pages[b / 4] >> (b % 4 * SIFT_BLK_PAGES)) & 0xffff) * g->w;

		t->base[b] = n;
		n += sift_popcount(off, len);
		off += len;
	}
	t->base[SIFT_BLKS_PER_SB] = n;
}

/* tf of every posting of the term's group in t->tf */
static void
term_decode_group(MemoryContext cx, RkTerm *t)
{
	uint32		n = t->base[SIFT_BLKS_PER_SB];

	if (n + SIFT_KERN_PAD > t->tfcap)
	{
		t->tfcap = Max(n + SIFT_KERN_PAD, 2 * t->tfcap);
		SIFT_REGROW_IN(cx, t->tf, t->tfcap);
	}
	sift_post_group_tf(t->gc, t->tf);
	t->tf_whole = true;
}

/*
 * The tf of the term's postings in block b, for the scorer that reads them next (NULL: all 1). A block that is scored on its own decodes its own
 * postings into the shared block buffer; a term that scores several blocks of the group, or a block that is a third of it, decodes the group once.
 */
static const uint8 *
term_block_tf(MemoryContext cx, RkTerm *t, int b, RankWork *wk)
{
	uint32		rank,
				cnt;

	if (!t->based)
		term_bases(t);
	if (t->all_tf1)
		return NULL;
	rank = t->base[b];
	cnt = t->base[b + 1] - rank;
	if (!t->tf_whole && (t->nblk_tf >= BLK_TF_LAZY_MAX || cnt * 3 >= t->base[SIFT_BLKS_PER_SB]))
		term_decode_group(cx, t);
	if (t->tf_whole)
		return t->tf + rank;
	sift_post_block_tf(t->gc, rank, cnt, wk->blk_tf);
	t->nblk_tf++;
#ifdef SIFT_TESTING
	if (sift_test_block_tf_check)
	{
		SiftPostStats saved = sift_post_stats;
		uint8	   *all = palloc(t->base[SIFT_BLKS_PER_SB] + SIFT_KERN_PAD);

		sift_post_group_tf(t->gc, all);
		sift_post_stats = saved;
		SIFT_INVARIANT(memcmp(all + rank, wk->blk_tf, cnt) == 0, "block tf differs from the group tf at rank %u of %u", rank, cnt);
		pfree(all);
	}
#endif
	return wk->blk_tf;
}

static inline bool
term_has(const RkTerm *t, int b)
{
	return t->g && (t->g->pages[b / 4] >> ((b % 4) * 16) & 0xffff) != 0;
}

/* Does the term score block b: it has postings there and can still matter (block_terms) */
static inline bool
term_in_block(const RkTerm *t, int b)
{
	return t->act && term_has(t, b);
}

/*
 * Marks the terms that can lift a document over theta in block b: a term
 * whose own bound, with the other leaves at their best, cannot exceed theta
 * never decides a selected score (the leaf takes the max over its terms), so
 * it is not scored. False when no term can.
 */
static inline float4
term_block_ub(const SiftPlan *p, const RankSeg *rs, int leaf, RkTerm *t, int b)
{
	float4		v = t->ubw * (float4) t->eff_bb[b];

	if (sift_post_has_bmw128(t->gc))
	{
		const SiftBm25 *bm = (p->leaves[leaf].field && p->fscored && sift_seg_nfields(p->seg[rs->s]) > 0) ?
			&p->bmf[p->leaves[leaf].field - 1] : &p->bm;
		float4		bmw_ub;

		if (!t->based)
			term_bases(t);
		bmw_ub = sift_post_bmw128_ub(t->gc, t->g->base + t->base[b], t->g->base + t->base[b + 1],
									 bm->k1, bm->b, bm->avgdl, t->w);
		if (bmw_ub >= 0.0f && bmw_ub < v)
			v = bmw_ub;
	}
	return v;
}

bool
block_terms(SiftPlan *p, RankSeg *rs, int b, float4 theta, float4 *ub)
{
	for (int i = 0; i < p->nleaves; i++)
	{
		RkTerm	   *t = rs->term + rs->first[i];

		ub[i] = 0;
		for (int j = 0; p->leaves[i].scoring && j < p->leaves[i].nterms[rs->s]; j++)
		{
			t[j].act = term_has(&t[j], b);
			if (t[j].act)
			{
				t[j].blk_ub = term_block_ub(p, rs, i, &t[j], b);
				ub[i] = Max(ub[i], t[j].blk_ub);
			}
			else
				t[j].blk_ub = 0;
		}
	}
	double		total = 0,
				slack = sum_ub_slack(p->nleaves);

	for (int i = 0; i < p->nleaves; i++)
		total += (double) ub[i];
	if (!(total * slack > (double) theta))
		return false;
	for (int i = 0; i < p->nleaves; i++)
	{
		RkTerm	   *t = rs->term + rs->first[i];
		double		other = total - (double) ub[i];

		for (int j = 0; p->leaves[i].scoring && p->leaves[i].nterms[rs->s] > 1 && j < p->leaves[i].nterms[rs->s]; j++)
		{
			float4		v = t[j].act ? t[j].blk_ub : 0;

			t[j].act = t[j].act && (v >= ub[i] || (other + (double) v) * slack > (double) theta);
		}
	}
	return true;
}

/*
 * The pages of block b that can lift a document over theta: bit i is set when the best the leaves can reach on page i, over the
 * terms that score the block (block_terms) and have postings on the page, is above theta. The ub of a leaf in the block assumes all
 * of its terms on every page; most pages hold few of them.
 */
uint32
block_live(SiftPlan *p, RankSeg *rs, int b, float4 theta)
{
	uint32		live = 0;
	float4		pub[SIFT_BLK_PAGES] = {0};

	for (int i = 0; i < p->nleaves; i++)
	{
		const RkTerm *t = rs->term + rs->first[i];
		float4		lm[SIFT_BLK_PAGES] = {0};

		/* a leaf of one word, the common one: its bound goes to the pages it has, no row to zero and add (a sum with 0 is exact) */
		if (p->leaves[i].scoring && p->leaves[i].nterms[rs->s] == 1)
		{
			float4		v;

			if (!term_in_block(&t[0], b))
				continue;
			v = t[0].blk_ub;
			for (uint32 m = t[0].g->pages[b / 4] >> ((b % 4) * 16) & 0xffff; m; m &= m - 1)
				pub[pg_rightmost_one_pos32(m)] += v;
			continue;
		}
		for (int j = 0; p->leaves[i].scoring && j < p->leaves[i].nterms[rs->s]; j++)
		{
			float4		v;

			if (!term_in_block(&t[j], b))
				continue;
			v = t[j].blk_ub;
			for (uint32 m = t[j].g->pages[b / 4] >> ((b % 4) * 16) & 0xffff; m; m &= m - 1)
			{
				int			pg = pg_rightmost_one_pos32(m);

				lm[pg] = Max(lm[pg], v);
			}
		}
		for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
			pub[pg] += lm[pg];
	}
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		live |= (uint32) (pub[pg] > theta) << pg;
	return live;
}

static void
zero_rows(float4 *buf, const uint64 *mask)
{
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			if (mask[pg * SIFT_OFFMASK_WORDS + k])
			{
				memset(buf + pg * SIFT_KERN_SLOTS, 0, SIFT_KERN_SLOTS * sizeof(float4));
				break;
			}
}

static void
add_rows(float4 *dst, const float4 *src, const uint64 *mask)
{
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			for (uint64 m = mask[pg * SIFT_OFFMASK_WORDS + k]; m; m &= m - 1)
			{
				int			i = pg * SIFT_KERN_SLOTS + k * 64 + pg_rightmost_one_pos64(m);

				dst[i] += src[i];
			}
}

static inline bool
offmask_any(const uint64 *m, int npages)
{
	uint64		any = 0;

	for (int i = 0; i < npages * SIFT_OFFMASK_WORDS; i++)
		any |= m[i];
	return any != 0;
}

/* dst += this leaf's contribution in block b to the documents of cand */
static void
leaf_accum(SiftPlan *p, RankSeg *rs, int leaf, int b, const uint64 *cand, float4 *dst, RankWork *wk)
{
	RkTerm	   *t = rs->term + rs->first[leaf];
	int			nt = p->leaves[leaf].nterms[rs->s],
				np = 0;
	bool		first = true;
	const float4 *knorm = p->leaves[leaf].field ? wk->lknorm[p->leaves[leaf].field - 1] : wk->knorm;
	int			ph = p->leaves[leaf].optional;

	if (rs->phrase_group && ph >= 0)
	{
		const sift_grp *g = rs->phrase_group[ph];

		if (g == NULL || !term_mask(g, b, wk->flt))
			return;
		sift_offmask_and(wk->flt[0], wk->flt[0], cand, SIFT_BLK_PAGES);
		cand = wk->flt[0];
	}

	for (int i = 0; i < nt; i++)
		np += term_in_block(&t[i], b);
	if (np == 0)
		return;
	if (np > 1)
	{
		memset(wk->lu, 0, sizeof(BlockMask));
		for (int i = 0; i < nt; i++)
			if (term_in_block(&t[i], b))
			{
				term_mask(t[i].g, b, wk->tm);
				sift_offmask_and(wk->tmc[0], wk->tm[0], cand, SIFT_BLK_PAGES);
				sift_offmask_or(wk->lu[0], wk->lu[0], wk->tmc[0], SIFT_BLK_PAGES);
			}
		if (!offmask_any(wk->lu[0], SIFT_BLK_PAGES))
			return;
		zero_rows(wk->leafbuf, wk->lu[0]);
	}
	for (int i = 0; i < nt; i++)
	{
		float4	   *out = np == 1 ? dst : wk->leafbuf;

		if ((i & 63) == 0)
			CHECK_FOR_INTERRUPTS();
		if (!term_in_block(&t[i], b))
			continue;
		term_mask(t[i].g, b, wk->tm);
		sift_offmask_and(wk->tmc[0], wk->tm[0], cand, SIFT_BLK_PAGES);
		if (!offmask_any(wk->tmc[0], SIFT_BLK_PAGES))
			continue;
		if (!first)
		{
			zero_rows(wk->tmp, wk->tmc[0]);
			out = wk->tmp;
		}
		sift_kern->bm25_sel(out, wk->tm[0], cand, SIFT_BLK_PAGES, term_block_tf(p->mcxt, &t[i], b, wk), knorm, t[i].w);
		if (!first)
			sift_kern->max_merge(wk->leafbuf, wk->tmp, wk->tmc[0], SIFT_BLK_PAGES);
		first = false;
	}
	if (np > 1)
		add_rows(dst, wk->leafbuf, wk->lu[0]);
}

/* The result documents of block b are those the filter keeps; false when none is left */
static bool
filter_result(const SiftPlan *p, const SiftFilterSB *fs, int b, RankWork *wk)
{
	uint64		any = 0;

	sift_filter_block(p->filter, fs, b, wk->flt);
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			any |= wk->res[pg][k] &= wk->flt[pg][k];
	return any != 0;
}

/* The result documents of block b are those of the bridge's offsets (all of a lossy page); false when none is left */
static bool
bridge_result(const SiftTidBridge *br, const SiftTidBridgeSB *bsb, int b, RankWork *wk)
{
	uint64		pages = sift_tidbridge_block_mask(br, bsb, b, wk->flt, NULL),
				any = 0;

	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		if (pages >> pg & 1)
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				any |= wk->res[pg][k] &= wk->flt[pg][k];
		else
			memset(wk->res[pg], 0, sizeof(wk->res[pg]));
	return any != 0;
}

/* The pages of the block with a candidate */
static uint32
res_pages(const RankWork *wk)
{
	uint32		want = 0;

	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		uint64		w = 0;

		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			w |= wk->res[pg][k];
		want |= (uint32) (w != 0) << pg;
	}
	return want;
}

/* The code of value v in a block of ab: 0 below its base, else v - base + 1, and 2^62 for any value beyond what a code can be */
static uint64
attr_code(const SiftAttrBlock *ab, int64 v)
{
	uint64		d;

	if (v < ab->base)
		return 0;
	d = (uint64) v - (uint64) ab->base;
	return d >= (UINT64CONST(1) << 62) ? (UINT64CONST(1) << 62) : d + 1;
}

/*
 * The codes of a block that pass a test, as SiftAttrCodes has them: a comparison is a range of codes (codes 1 .. unk - 1 stand for the values the
 * block holds, 0 for NULL, unk for unknown, which always passes), <> two ranges, IN a table of bytes. False for an IN over more codes than
 * SIFT_ATTR_TABLE: the caller tests the decoded values.
 */
static bool
attr_codes(const SiftAttrTest *at, const SiftAttrBlock *ab, RankWork *wk, SiftAttrCodes *c)
{
	uint64		top = ab->unk - 1,
				v = attr_code(ab, at->v),
				none = ab->unk + 1;

	*c = (SiftAttrCodes) {1, top, none, none, ab->unk, NULL};
	switch (at->op)
	{
		case SIFT_AT_EQ:
			c->lo1 = c->hi1 = v;
			break;
		case SIFT_AT_LT:
			c->hi1 = v == 0 ? 0 : v - 1;
			break;
		case SIFT_AT_LE:
			c->hi1 = v;
			break;
		case SIFT_AT_GT:
			c->lo1 = v + 1;
			break;
		case SIFT_AT_GE:
			c->lo1 = Max(v, 1);
			break;
		case SIFT_AT_NE:
			c->hi1 = v == 0 ? 0 : v - 1;
			c->lo2 = v + 1;
			c->hi2 = top;
			break;
		case SIFT_AT_ISNULL:
			c->lo1 = c->hi1 = 0;
			break;
		case SIFT_AT_IN:
		case SIFT_AT_NOT_IN:
			if (at->op == SIFT_AT_NOT_IN && at->nset == 0)
			{
				c->lo1 = c->hi1 = none;
				break;
			}
			if (ab->unk > SIFT_ATTR_TABLE)
				return false;
			if (wk->attab_test != at || wk->attab_base != ab->base || wk->attab_unk != ab->unk)
			{
				bool		in = at->op == SIFT_AT_IN;

				memset(wk->attab, in ? 0 : 1, ab->unk + 1 + SIFT_KERN_PAD);
				wk->attab[0] = 0;
				wk->attab[ab->unk] = 1;
				for (int i = 0; i < at->nset; i++)
					if (at->set[i] >= ab->base && attr_code(ab, at->set[i]) <= top)
						wk->attab[attr_code(ab, at->set[i])] = in ? 1 : 0;
				wk->attab_test = at;
				wk->attab_base = ab->base;
				wk->attab_unk = ab->unk;
			}
			c->table = wk->attab;
			return true;
		default:				/* SIFT_AT_NOTNULL */
			c->hi1 = ab->unk;
			break;
	}
	for (int r = 0; r < 2; r++)
	{
		uint64	   *lo = r ? &c->lo2 : &c->lo1,
				   *hi = r ? &c->hi2 : &c->hi1;

		*hi = Min(*hi, ab->unk);
		if (at->op != SIFT_AT_ISNULL)
			*lo = Max(*lo, 1);
		if (*lo > *hi)
			*lo = *hi = none;
	}
	return true;
}

/* Clears from wk->res the docs of the block that fail a test of an INCLUDE column (a doc whose value is unknown passes); false when none is left */
static bool
attr_filter(const SiftPlan *p, SiftSegment *seg, const SiftDocChunk *dc, int b, RankWork *wk)
{
	int			ncols = sift_seg_attr_ncols(seg);
	uint32		want = res_pages(wk);

	for (int t = 0; t < p->nattrs && want && ncols; t++)
	{
		const SiftAttrTest *at = &p->attrs[t];
		SiftAttrBlock ab;
		SiftAttrCodes c;
		bool		fast;

		if (at->col >= ncols)
			continue;
		sift_seg_block_attr(seg, dc, b, want, at->col, &ab);
		if (ab.norows)
			continue;
		fast = ab.width != SIFT_ATTR_RAW && attr_codes(at, &ab, wk, &c);
		for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		{
			if (ab.row[pg] == NULL)
				continue;
			if (fast)
				sift_kern->attr_mask(wk->res[pg], ab.row[pg], ab.width, ab.nslots[pg], &c);
			else
				sift_seg_attr_page_mask(&ab, pg, at, wk->res[pg], NULL);
		}
		want = res_pages(wk);
	}
	return want != 0;
}

/* Leaves by falling bound, equal bounds by leaf: the order the insertion of leaf_order makes */
#define LEAF_ORDER_SORT	16

static int
leaf_ub_cmp(const void *a, const void *b, void *arg)
{
	const float4 *ub = arg;
	int			x = *(const int *) a,
				y = *(const int *) b;

	if (ub[x] != ub[y])
		return ub[x] > ub[y] ? -1 : 1;
	return x < y ? -1 : x > y;
}

/*
 * The leaves present in the block (ub > 0) by descending bound, ties by leaf,
 * and rest[i], the sum of the bounds after ord[i]; returns their number.
 */
static int
leaf_order(const SiftPlan *p, const float4 *ub, int *ord, double *rest)
{
	int			n = 0;
	double		sum = 0;

	for (int i = 0; i < p->nleaves; i++)
		if (ub[i] > 0)
		{
			int			j = n++;

			if (n > LEAF_ORDER_SORT)
			{
				ord[j] = i;
				continue;
			}
			for (; j > 0 && ub[ord[j - 1]] < ub[i]; j--)
				ord[j] = ord[j - 1];
			ord[j] = i;
		}
	if (n > LEAF_ORDER_SORT)
		qsort_arg(ord, n, sizeof(int), leaf_ub_cmp, (void *) ub);
	for (int k = n - 1; k >= 0; k--)
	{
		rest[k] = sum;
		sum += ub[ord[k]];
	}
	return n;
}

/*
 * Term-at-a-time over the leaves with the best bounds first: after each leaf
 * the documents that cannot reach theta even with every remaining leaf at its
 * bound leave the candidates (wk->res). The partial sums here add in bound
 * order and only decide that; the scores of the survivors are summed in leaf
 * order afterwards. The margin covers the rounding of the two orders (the
 * bounds carry their own slack). False when no candidate is left.
 */
static bool
prune_leaves(SiftPlan *p, RankSeg *rs, int b, float4 theta, RankWork *wk, const int *ord, const double *rest, int n)
{
	float4		margin = sum_margin(n, theta);

	zero_rows(wk->part, wk->res[0]);
	for (int k = 0; k < n - 1; k++)
	{
		if ((k & 63) == 0)
			CHECK_FOR_INTERRUPTS();
		leaf_accum(p, rs, ord[k], b, wk->res[0], wk->part, wk);
		if (!sift_kern->prune_gt(wk->res[0], wk->part, SIFT_BLK_PAGES, (float4) (theta - rest[k] - margin)))
			return false;
	}
	return true;
}

/* wk->scores of the documents of cand: the leaves added in leaf order, as the reference does */
static void
score_canonical(SiftPlan *p, RankSeg *rs, int b, const uint64 *cand, RankWork *wk)
{
	zero_rows(wk->scores, cand);
	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].scoring)
		{
			if ((i & 63) == 0)
				CHECK_FOR_INTERRUPTS();
			leaf_accum(p, rs, i, b, cand, wk->scores, wk);
		}
}

static inline bool
ord_is_canonical(const int *ord, int n)
{
	for (int k = 1; k < n; k++)
		if (ord[k] < ord[k - 1])
			return false;
	return true;
}

/*
 * The scores of a block with the candidates pruned leaf by leaf: the last leaf is added to the partial sums of the survivors, and when
 * the leaves went in leaf order those sums are the scores (nothing is scored twice). Else the documents above theta - margin, the few
 * the partial sums of the bound order let through, are scored again in leaf order, on their own.
 */
static int
score_pruned(SiftPlan *p, RankSeg *rs, int b, float4 theta, RankWork *wk, const int *ord, const double *rest, int n)
{
	uint64	   *cand = &wk->cand[0][0];
	int			ncand;

	if (!prune_leaves(p, rs, b, theta, wk, ord, rest, n))
		return 0;
	leaf_accum(p, rs, ord[n - 1], b, wk->res[0], wk->part, wk);
	if (ord_is_canonical(ord, n))
		return sift_kern->select_gt(wk->slot, wk->vals, wk->part, wk->res[0], SIFT_BLK_PAGES, theta);
	ncand = sift_kern->select_gt(wk->slot, wk->vals, wk->part, wk->res[0], SIFT_BLK_PAGES, theta - sum_margin(n, theta));
	if (ncand == 0)
		return 0;
	memset(wk->cand, 0, sizeof(BlockMask));
	for (int j = 0; j < ncand; j++)
		cand[wk->slot[j] / 64] |= UINT64CONST(1) << (wk->slot[j] % 64);
	score_canonical(p, rs, b, cand, wk);
	return sift_kern->select_gt(wk->slot, wk->vals, wk->scores, cand, SIFT_BLK_PAGES, theta);
}

/* Tighten cached live block upper bounds for active terms of a dirty block (only over all-dead masks) */
static void
tighten_dirty_block(SiftPlan *p, RankSeg *rs, const SiftDocChunk *dc, int b, RankWork *wk)
{
	SiftSegment *seg = p->seg[rs->s];

	for (int i = 0; i < p->nleaves; i++)
	{
		RkTerm	   *t = rs->term + rs->first[i];

		for (int j = 0; p->leaves[i].scoring && j < p->leaves[i].nterms[rs->s]; j++)
		{
			uint32		live_pages;

			if (!term_in_block(&t[j], b) || t[j].post_off == UINT64_MAX || t[j].bb == NULL || t[j].eff_bb[b] == 0)
				continue;
			if (!term_mask(t[j].g, b, wk->tm) || !sift_deadkeys_live_block(seg, dc, b, wk->tm, wk->tmc, &live_pages))
				continue;
			t[j].eff_bb[b] = sift_deadkeys_tighten_bound(seg, dc, b, t[j].post_off, p->bm.k1, p->bm.b,
														 p->leaves[i].field, t[j].eff_bb[b],
														 wk->tm, wk->tmc, live_pages,
														 live_pages ? term_block_tf(p->mcxt, &t[j], b, wk) : NULL, wk->zero);
			rs->has_live_bounds = true;
		}
	}
}

/*
 * Scores block b of the unit's SB for the group's result documents on the
 * pages of live (block_live); returns the candidates above theta in
 * wk->slot / wk->vals. ub is the bound of each leaf in the block.
 */
int
score_block(SiftRanker *r, RankSeg *rs, const sift_grp *g, const SiftFilterSB *fs, const SiftTidBridgeSB *bsb, const SiftDocChunk *dc, int b,
			float4 theta, const float4 *ub, uint32 live)
{
	SiftPlan   *p = r->plan;
	RankWork   *wk = r->wk;
	SiftSegment *seg = p->seg[rs->s];
	bool		any = false,
				dead_hit;
	uint32		want = 0;
	int			n,
				nsel;

	CHECK_FOR_INTERRUPTS();
	n = leaf_order(p, ub, r->ord, r->rest);
	if (g == NULL)
	{
		kids_skip(rs, theta, n, r->ord, r->rest, ub, true);
		kids_mask(rs, b, live, wk);
	}
	else if (!term_mask(g, b, wk->res))
		memset(wk->res, 0, sizeof(BlockMask));
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
		if (!(live >> pg & 1))
			memset(wk->res[pg], 0, sizeof(wk->res[pg]));
	dead_hit = sift_deadkeys_clear(seg, dc->sb, b, wk->res);
	if (fs && !filter_result(p, fs, b, wk))
		return 0;
	if (bsb && !bridge_result(p->bridge, bsb, b, wk))
		return 0;
	if (p->nattrs && !attr_filter(p, seg, dc, b, wk))
		return 0;
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		uint64		cand = 0;

		for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
			cand |= wk->res[pg][k];
		want |= (uint32) (cand != 0) << pg;
	}
	if (!want)
	{
		if (dc->dirty || dead_hit)
			tighten_dirty_block(p, rs, dc, b, wk);
		return 0;
	}
	sift_seg_block_dl(seg, dc, b, want, wk->dl);
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		uint64		cand = want >> pg & 1;

		if (wk->dl[pg] == NULL)
			wk->dl[pg] = wk->zero;
		if (dc->dirty && cand)
			cand = sift_seg_page_mask_live(seg, dc, b * SIFT_BLK_PAGES + pg, wk->res[pg]);
		any |= cand != 0;
	}
	if (!any)
	{
		if (dc->dirty || dead_hit)
			tighten_dirty_block(p, rs, dc, b, wk);
		return 0;
	}
	sift_kern->knorm(wk->knorm, wk->dl, wk->res[0], SIFT_BLK_PAGES, &p->bm);
	rank_field_knorm(p, seg, dc, b, want, wk);
	if (n > 1 && theta > -INFINITY)
		nsel = score_pruned(p, rs, b, theta, wk, r->ord, r->rest, n);
	else
	{
		score_canonical(p, rs, b, wk->res[0], wk);
		nsel = sift_kern->select_gt(wk->slot, wk->vals, wk->scores, wk->res[0], SIFT_BLK_PAGES, theta);
	}
	if (dc->dirty || dead_hit)
		tighten_dirty_block(p, rs, dc, b, wk);
	return nsel;
}

static inline bool
pages_overlap(const uint64 a[4], const uint64 b[4])
{
	return ((a[0] & b[0]) | (a[1] & b[1]) | (a[2] & b[2]) | (a[3] & b[3])) != 0;
}

static bool
cur_pages_match(sift_cur *c, uint32 gid, const uint64 mask[4])
{
	uint64		pbuf[4];

	if (c->cur_kind != 1)
		return true;
	if (sift_cur_peek_gid(c, gid) != gid)
		return false;
	if (c->state == 1 && c->g.gid == gid)
		return pages_overlap(c->g.pages, mask);
	return !sift_cur_peek_pages(c, pbuf) || pages_overlap(pbuf, mask);
}

static const sift_grp *
seek_eq_cand(sift_cur *c, uint32 gid, const uint64 mask[4])
{
	if (mask != NULL)
	{
		if (c->cur_kind == 1 && !cur_pages_match(c, gid, mask))
			return NULL;
		if (c->cur_kind == 2)
			for (int i = 0; i < c->op.k; i++)
				if (!cur_pages_match(c->op.kid[i], gid, mask))
					return NULL;
	}
	return sift_seek_eq(c, gid);
}

/*
 * Seek OR-root children for superblock gid, skipping any scoring-leaf child that has no postings in
 * the surviving scoring blocks (blk_mask) or is non-essential across all surviving blocks.
 */
static bool
rank_or_kids_seek(SiftRanker *r, RankSeg *rs, uint32 gid, uint32 blk_mask, float4 theta, const uint64 *cmask, uint64 pages[4])
{
	SiftPlan   *p = r->plan;
	int			nk,
				n;
	sift_cur  **kid = sift_cur_or_kids(rs->root, &nk);
	float4	   *ub = r->leafub;
	bool		all_kid = true;

	memset(pages, 0, 4 * sizeof(uint64));
	for (int i = 0; i < p->nleaves; i++)
	{
		ub[i] = 0;
		if (!p->leaves[i].scoring)
			continue;
		if (!rs->leaf_kid[i])
			all_kid = false;
		for (int j = 0; j < p->leaves[i].nterms[rs->s]; j++)
		{
			RkTerm	   *t = &rs->term[rs->first[i] + j];

			if (!t->live)
				continue;
			if (!t->located)
				term_locate_bound(p->seg[rs->s], rs, t, gid);
			if (t->bb == NULL)
				continue;
			for (uint32 m = blk_mask; m; m &= m - 1)
			{
				int			b = pg_rightmost_one_pos32(m);

				if (t->eff_bb[b] > 0)
					ub[i] = Max(ub[i], t->ubw * (float4) t->eff_bb[b]);
			}
		}
	}
	n = leaf_order(p, ub, r->ord, r->rest);
	kids_skip(rs, all_kid ? theta : -INFINITY, n, r->ord, r->rest, ub, false);
	for (int i = 0; i < nk; i++)
	{
		int			leaf = rs->kidleaf[i];

		if (leaf >= 0 && (ub[leaf] == 0 || rs->kidskip[i]))
		{
			rs->ug[i] = NULL;
#ifdef SIFT_TESTING
			sift_rank_stats.bmw_kid_skips++;
#endif
			continue;
		}
		rs->ug[i] = seek_eq_cand(kid[i], gid, cmask);
		for (int w = 0; rs->ug[i] && w < 4; w++)
			pages[w] |= rs->ug[i]->pages[w];
	}
	return (pages[0] | pages[1] | pages[2] | pages[3]) != 0;
}

/*
 * Seeks the segment's root cursor(s) to gid with candidate page-mask peeking (filter/bridge)
 * and BMW OR-child skipping.
 */
bool
rank_seek_unit_pages(SiftRanker *r, RankSeg *rs, uint32 gid, uint32 blk_mask, float4 theta,
					 const SiftFilterSB *fs, const SiftTidBridgeSB *bsb,
					 const sift_grp **gp, uint64 pages[4])
{
	uint64		cand[4];
	const uint64 *cmask = NULL;
	bool		have;

	if (fs && bsb)
	{
		if (!sift_tidbridge_intersect_pages(bsb, fs->pages, cand))
		{
#ifdef SIFT_TESTING
			sift_rank_stats.bridge_docmap_skips++;
#endif
			*gp = NULL;
			return false;
		}
		cmask = cand;
	}
	else if (fs)
		cmask = fs->pages;
	else if (bsb)
		cmask = bsb->page_mask;
	if (rs->nug > 0)
	{
		*gp = NULL;
		have = rank_or_kids_seek(r, rs, gid, blk_mask, theta, cmask, pages);
	}
	else
	{
		const sift_grp *g = seek_eq_cand(rs->root, gid, cmask);

		*gp = g;
		have = g != NULL;
		if (have)
			memcpy(pages, g->pages, 4 * sizeof(uint64));
	}
	if (have && cmask != NULL)
	{
		uint64		any = 0;

		for (int w = 0; w < 4; w++)
			any |= pages[w] &= cmask[w];
		have = any != 0;
	}
#ifdef SIFT_TESTING
	if (!have && bsb != NULL)
		sift_rank_stats.bridge_docmap_skips++;
#endif
	return have;
}
