/*
 * test/unit/bm25/bounds_huge.c - leaf_bounds and unit_add (bm25/bounds.c):
 * O(nsb) nt-way min-heap merge (never O(nt * nsb) or int-wrap) and huge allocations.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/bounds.c"

static void
stub_ub_accum(float4 *ub, const uint8 *bounds, float4 w, int n)
{
	for (int i = 0; i < n; i++)
		ub[i] += w * (float4) bounds[i];
}

static SiftKernels test_kern = {.ub_accum = stub_ub_accum};
const SiftKernels *sift_kern = &test_kern;

typedef struct MockTermBounds
{
	const SiftGroupBounds *gb;
	int			n;
} MockTermBounds;

const SiftGroupBounds *
sift_post_bounds(SiftPostingCursor *c, int *n)
{
	const MockTermBounds *m = (const MockTermBounds *) c;

	*n = m->n;
	return m->gb;
}

float4
sift_leaf_ub_weight(const SiftPlan *p, const EvalLeaf *l, int s, float4 w)
{
	return w;
}

static void
check_leaf_bounds_overlap(void *arg)
{
	/* 100 overlapping terms x 200,000 superblocks = 20M raw entries (1.36 GB if materialized O(nt*nsb)),
	 * but only 200,000 distinct superblocks (13.6 MB with nt-way min-heap merge). */
	const int	nt = 100;
	const int	nsb = 200000;
	SiftGroupBounds *gb = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nsb * sizeof(SiftGroupBounds));
	MockTermBounds *mocks = palloc(nt * sizeof(MockTermBounds));
	SiftPostingCursor **pcs = palloc(nt * sizeof(SiftPostingCursor *));
	LeafTerm   *lterms = palloc0(nt * sizeof(LeafTerm));
	int			nterms[1] = {nt};
	LeafTerm   *terms_ptr[1] = {lterms};
	EvalLeaf	leaf = {.scoring = true, .nterms = nterms, .terms = terms_ptr};
	SiftSegment *segs[1] = {NULL};
	SiftPlan	plan = {.mcxt = CurrentMemoryContext, .nsegs = 1, .seg = segs, .nleaves = 1, .leaves = &leaf};
	LeafUB		lub = {0};
	SiftPostingCursor ***leafpc = palloc(sizeof(SiftPostingCursor **));
	RankSeg		rs = {.s = 0, .lub = &lub, .cs = {.leafpc = leafpc}};

	for (int j = 0; j < nsb; j++)
	{
		gb[j].gid = (uint32) j;
		gb[j].bound = (uint8) (j % 250 + 1);
		memset(gb[j].blk_bound, gb[j].bound, SIFT_BLKS_PER_SB);
	}
	leafpc[0] = pcs;
	for (int i = 0; i < nt; i++)
	{
		mocks[i] = (MockTermBounds) {gb, nsb};
		pcs[i] = (SiftPostingCursor *) &mocks[i];
		lterms[i].w = (float4) (i + 1);
	}
	leaf_bounds(&plan, &rs, 0, CurrentMemoryContext);
	SIFT_CHECKF(lub.n == nsb, "expected %d merged superblocks, got %d", nsb, lub.n);
	SIFT_CHECKF(lub.list[0].gid == 0 && lub.list[nsb - 1].gid == (uint32) (nsb - 1),
				"merged gid endpoints mismatch");
	SIFT_CHECKF(lub.list[0].ub[0] == (float4) nt * (float4) gb[0].blk_bound[0],
				"expected max bound %g, got %g", (float4) nt * gb[0].blk_bound[0], lub.list[0].ub[0]);
}

static void
check_leaf_bounds_huge(void *arg)
{
	/* 2 disjoint terms x 8,000,000 superblocks = 16,000,000 GidUB entries (1.088 GB > MaxAllocSize) */
	const int	nsb = 8000000;
	SiftGroupBounds *gb0 = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nsb * sizeof(SiftGroupBounds));
	SiftGroupBounds *gb1 = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nsb * sizeof(SiftGroupBounds));
	MockTermBounds mocks[2] = {{gb0, nsb}, {gb1, nsb}};
	SiftPostingCursor *pcs[2] = {(SiftPostingCursor *) &mocks[0], (SiftPostingCursor *) &mocks[1]};
	LeafTerm	lterms[2] = {{.w = 1.0f}, {.w = 2.0f}};
	int			nterms[1] = {2};
	LeafTerm   *terms_ptr[1] = {lterms};
	EvalLeaf	leaf = {.scoring = true, .nterms = nterms, .terms = terms_ptr};
	SiftSegment *segs[1] = {NULL};
	SiftPlan	plan = {.mcxt = CurrentMemoryContext, .nsegs = 1, .seg = segs, .nleaves = 1, .leaves = &leaf};
	LeafUB		lub = {0};
	SiftPostingCursor **leafpc[1] = {pcs};
	RankSeg		rs = {.s = 0, .lub = &lub, .cs = {.leafpc = leafpc}};

	for (int j = 0; j < nsb; j++)
	{
		gb0[j].gid = (uint32) (2 * j);
		gb1[j].gid = (uint32) (2 * j + 1);
		memset(gb0[j].blk_bound, 1, SIFT_BLKS_PER_SB);
		memset(gb1[j].blk_bound, 1, SIFT_BLKS_PER_SB);
	}
	leaf_bounds(&plan, &rs, 0, CurrentMemoryContext);
	SIFT_CHECKF(lub.n == 2 * nsb, "expected %d superblocks, got %d", 2 * nsb, lub.n);
}

static void
check_unit_add_huge(void *arg)
{
	EvalLeaf	leaf = {.scoring = false};
	EvalNode	root = {.kind = EN_LEAF, .leaf = 0};
	SiftPlan	plan = {.mcxt = CurrentMemoryContext, .nleaves = 1, .leaves = &leaf, .root = &root};
	SiftRanker	r = {.plan = &plan};
	const float4 *ubp[1] = {NULL};
	int64		cap = (int64) (MaxAllocSize / sizeof(Unit)) / 2 + 1;
	int64		nunits = cap;
	Unit	   *units = MemoryContextAllocHuge(CurrentMemoryContext, (Size) cap * sizeof(Unit));

	unit_add(&r, 0, 1, ubp, &units, &nunits, &cap);
	SIFT_CHECKF(nunits == (int64) (MaxAllocSize / sizeof(Unit)) / 2 + 2, "unit_add count mismatch");
	SIFT_CHECKF((Size) cap * sizeof(Unit) > MaxAllocSize, "unit_add cap did not grow past MaxAllocSize");
}

int
main(void)
{
	SIFT_CHECKF(pgshim_try(check_leaf_bounds_overlap, NULL), "leaf_bounds overlap failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_leaf_bounds_huge, NULL), "leaf_bounds huge failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_unit_add_huge, NULL), "unit_add huge failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}

bool sift_seg_apply_live_bounds(SiftSegment *seg, uint64 post_off, uint32 sb, const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB]) { pgshim_unreached("sift_seg_apply_live_bounds"); }
