/*
 * rank_int.h - what rank.c and rank_search.c share: the includes and the functions that cross them.
 */
#ifndef SIFT_BM25_RANK_INT_H
#define SIFT_BM25_RANK_INT_H


#include <math.h>

#include "bm25/deadkeys.h"
#include "bm25/eval/eval.h"
#include "bm25/eval/int.h"
#include "bm25/segment/segment.h"
#include "core/cmp.h"


/*
 * How a search walks its units (chosen once per ranker by rank_choose_mode, the same on every host; no setting):
 * BATCH_BMW      units by descending bound, handed to the scorer in batches that run in ascending (segment, gid) order
 * MAXSCORE_SB    the best units seed the threshold, then every unit in ascending order, the ones whose bound is out of reach skipped
 * CONJUNCTIVE    as MAXSCORE_SB, for a root AND: the groups are aligned on their gids and page masks before anything is decoded
 */
typedef enum SiftRankMode
{
	SIFT_RM_BATCH_BMW = 0,
	SIFT_RM_MAXSCORE_SB = 1,
	SIFT_RM_CONJUNCTIVE = 2
} SiftRankMode;

/* The units a streamed search ranks first, before it sweeps the rest in order */
#define RANK_SEED	32

typedef struct UnitStream UnitStream;

/* Shared ascending candidate superblock iterator over SiftFilter, SiftTidBridge, or their intersection */
typedef struct SiftCandIter
{
	const SiftFilter *flt;
	const SiftTidBridge *br;
	int64		fi;
	uint32		bi;
	uint32		sb_hi;
} SiftCandIter;

extern bool unit_make(const SiftRanker *r, int s, uint32 gid, const float4 *const *ubp, Unit *out);
extern const SiftGroupBounds *term_bound_find(const RkTerm *t, uint32 gid);
extern bool leaf_bound_at(const SiftPlan *p, const RankSeg *rs, int leaf, uint32 gid, float4 *ub);
extern int64 filter_first_sb(const SiftFilter *f, uint32 sb);
extern uint32 bridge_first_sb(const SiftTidBridge *br, uint32 sb);
extern uint64 cand_sb_count(const SiftFilter *f, const SiftTidBridge *br, uint32 sb_lo, uint32 sb_hi);
extern void cand_iter_init(SiftCandIter *it, const SiftFilter *f, const SiftTidBridge *br, uint32 sb_lo, uint32 sb_hi);
extern uint32 cand_iter_next(SiftCandIter *it);
extern bool rank_seek_unit_pages(SiftRanker *r, RankSeg *rs, uint32 gid, uint32 blk_mask, float4 theta,
								 const SiftFilterSB *fs, const SiftTidBridgeSB *bsb,
								 const sift_grp **gp, uint64 pages[4]);

/* rank_stream.c */
extern int rank_seed_units(SiftRanker *r, Unit *seed);
extern UnitStream *unit_stream_open(SiftRanker *r, int s, const Unit *seed, int nseed);
extern UnitStream *unit_stream_open_range(SiftRanker *r, int s, uint32 sb_lo, uint32 sb_hi, const Unit *seed, int nseed);
extern int unit_stream_batch(UnitStream *st, const SiftTopK *tk, Unit *batch, int size);
extern bool unit_stream_next_theta(UnitStream *st, float4 theta, Unit *u);
extern int64 rank_par_seg_plan(const SiftRanker *r, int *out_nchunks);
extern void rank_par_seg_bounds(const SiftRanker *r, int nchunks, int64 task, int *seg, uint32 *sb_lo, uint32 *sb_hi);
extern void rank_par_seg_run(SiftRanker *r, SiftTopK *tk, int nchunks, int64 task);
extern void rank_unit(SiftRanker *r, const Unit *u, SiftTopK *tk);
extern float4 rank_theta(const SiftRanker *r, const SiftTopK *tk);

static inline const SiftGroupBounds *
rank_group_bound(const RkTerm *t, int i)
{
	return t->gb ? &t->gb[i] : sift_post_window_bound(t->pc, i);
}

static inline bool
apply_live_bounds(SiftSegment *seg, uint64 post_off, uint32 gid,
				  const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB])
{
	bool		persisted = sift_seg_apply_live_bounds(seg, post_off, gid, disk, out);

	if (sift_deadkeys_apply_bounds(seg, post_off, gid, persisted ? out : disk, out))
		return true;
	return persisted;
}

static inline const uint8 *
term_blk_bounds(SiftSegment *seg, bool has_live_bounds, uint64 post_off, uint32 gid,
				const uint8 disk[SIFT_BLKS_PER_SB], uint8 buf[SIFT_BLKS_PER_SB])
{
	if (has_live_bounds && post_off != UINT64_MAX &&
		apply_live_bounds(seg, post_off, gid, disk, buf))
		return buf;
	return disk;
}

static inline void
term_locate_bound(SiftSegment *seg, const RankSeg *rs, RkTerm *t, uint32 gid)
{
	t->bb = term_bound_find(t, gid);
	t->located = true;
	if (t->bb)
	{
		if (!rs->has_live_bounds || t->post_off == UINT64_MAX ||
			!apply_live_bounds(seg, t->post_off, gid, t->bb->blk_bound, t->eff_bb))
			memcpy(t->eff_bb, t->bb->blk_bound, sizeof(t->eff_bb));
	}
}

extern int unit_cmp(const void *a, const void *b);
extern void rank_sort_units(SiftRanker *r);
extern void rank_widen(SiftRanker *r, float4 theta);
extern void seg_rewind(RankSeg *rs);

/* What two float4 sums of the same n leaf scores near x, added in different orders, may differ by: never under 2^-16 of x */
static inline float4
sum_margin(int nleaves, float4 x)
{
	return fabsf(x) * (float4) Max(sum_ub_slack(nleaves) - 1.0, 1.0 / 65536);
}
extern bool block_terms(SiftPlan *p, RankSeg *rs, int b, float4 theta, float4 *ub);
extern int score_block(SiftRanker *r, RankSeg *rs, const sift_grp *g, const SiftFilterSB *fs, const SiftTidBridgeSB *bsb, const SiftDocChunk *dc, int b, float4 theta,
					   const float4 *ub, uint32 live);
extern uint32 block_live(SiftPlan *p, RankSeg *rs, int b, float4 theta);
extern void hot_forget(SiftRanker *r);
extern void rank_spill_end(SiftRanker *r);

static inline uint32
unit_block_mask(const Unit *u, float4 theta, const SiftFilterSB *fs, const SiftTidBridgeSB *bsb)
{
	uint32		mask = 0;

	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		if (u->ub[b] > theta &&
			(fs == NULL || sift_filter_has_block(fs, b)) &&
			(bsb == NULL || (bsb->page_mask[b / 4] >> ((b % 4) * SIFT_BLK_PAGES) & 0xffff) != 0))
			mask |= 1u << b;
	return mask;
}

static inline bool
unit_mask_pages(SiftPlan *p, const Unit *u, uint32 blk_mask, float4 theta, uint64 pages[4])
{
	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		if (!(blk_mask >> b & 1))
		{
			if (u->ub[b] > 0 && !(u->ub[b] > theta) && (pages[b / 4] >> ((b % 4) * 16) & 0xffff))
				p->stats.blocks_skipped++;
			pages[b / 4] &= ~(UINT64CONST(0xffff) << ((b % 4) * 16));
		}
	return (pages[0] | pages[1] | pages[2] | pages[3]) != 0;
}

/*
 * A binary min-heap of walkers by the superblock they stand on, for the walks that merge many of them: the one at the top has the smallest gid.
 * A key may lag behind its walker (walkers only move forward), so a reader refreshes the top until it is current.
 */
typedef struct GidEnt
{
	uint32		gid;
	int			idx;
} GidEnt;

static inline bool
gid_before(const void *unused, const GidEnt *a, const GidEnt *b)
{
	return a->gid < b->gid;
}

SIFT_DEFINE_HEAP(gid_heap, GidEnt, const void *, gid_before)

static inline void
gidheap_down(GidEnt *h, int n, int i)
{
	gid_heap_sift_down(h, (size_t) i, (size_t) n, NULL);
}

static inline void
gidheap_build(GidEnt *h, int n)
{
	gid_heap_heapify(h, (size_t) n, NULL);
}

static inline void
gidheap_push(GidEnt *h, int *n, GidEnt e)
{
	gid_heap_push(h, (size_t) (*n)++, e, NULL);
}

/* The walker at the top now stands on gid (UINT32_MAX: it is done and leaves the heap) */
static inline void
gidheap_top_to(GidEnt *h, int *n, uint32 gid)
{
	if (gid == UINT32_MAX)
		h[0] = h[--*n];
	else
		h[0].gid = gid;
	if (*n > 0)
		gidheap_down(h, *n, 0);
}

/* The walkers keyed gid, in no order, in out; stk is scratch of n entries */
static inline int
gidheap_at(const GidEnt *h, int n, uint32 gid, int *stk, int *out)
{
	int			nstk = 0,
				nout = 0;

	if (n > 0 && h[0].gid == gid)
		stk[nstk++] = 0;
	while (nstk > 0)
	{
		int			i = stk[--nstk];

		out[nout++] = h[i].idx;
		for (int c = 2 * i + 1; c <= 2 * i + 2 && c < n; c++)
			if (h[c].gid == gid)
				stk[nstk++] = c;
	}
	return nout;
}

/* The cursors of the narrowed leaves rewind when used first after a rewind of the segment */
static inline void
term_sync(RankSeg *rs, SiftPostingCursor *pc, uint32 *epoch)
{
	if (*epoch != rs->epoch)
		sift_post_rewind(pc);
	*epoch = rs->epoch;
}

#endif
