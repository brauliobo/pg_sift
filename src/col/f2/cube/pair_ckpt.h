/*
 * col/f2/cube/pair_ckpt.h - compact PairCheckpointV2 (SEC_SCOPE_PAIR_CKPT_V2, 0x041F)
 * and O(1)-RAM streaming pair iterators & merge-diff.
 */
#ifndef SIFT_COL_CUBE_PAIR_CKPT_H
#define SIFT_COL_CUBE_PAIR_CKPT_H

#include "col/f2/cube/meta.h"
#include "col/f2/cube/int.h"
#include "core/memtrack.h"
#include "core/steps.h"

typedef struct SiftPairRun
{
	int64		member;
	int64		key;
	uint64		mult;
} SiftPairRun;

typedef struct SiftPairIter
{
	bool		(*next) (void *arg, SiftPairRun *out);
	void		(*close) (void *arg);
	void	   *arg;
} SiftPairIter;

typedef void (*SiftPairDiffCb) (void *arg, int64 member, int64 key, uint64 old_mult, uint64 new_mult);

static inline bool
sift_pair_iter_next(SiftPairIter *it, SiftPairRun *out)
{
	return it->next(it->arg, out);
}

static inline void
sift_pair_iter_close(SiftPairIter *it)
{
	if (it != NULL)
		it->close(it->arg);
}

extern bool sift_pck2_check(const SiftScopeSection *s);
extern bool sift_pck2_exact(const SiftScopeSection *s);
extern uint32 sift_pck2_lookup(const SiftScopeSection *s, int64 member, int64 *keys, uint32 max);
extern void sift_pck2_write_iter(SiftScopeWrite *out, SiftPairIter *it, MemoryContext mcxt, uint64 pool_limit);
extern void sift_pck2_write_pairs(SiftScopeWrite *out, const SiftScopePairMap *pm);

extern SiftPairIter *sift_pck2_iter_open(const SiftScopeSection *s);
extern SiftPairIter *sift_pck2_iter_open_from(const SiftScopeSection *s, int64 start_member);
extern SiftPairIter *sift_ent_route_iter_open(const SiftScopeSection *s);
extern SiftPairIter *sift_spm_iter_open(const SiftScopePairMap *pm);
extern SiftPairIter *sift_spm_iter_open_from(const SiftScopePairMap *pm, int64 start_member);
extern SiftPairIter *sift_scope_member_iter_open(const SiftScopeMeta *m);

extern SiftScopePairMap *sift_pck2_pairmap(const SiftScopeSection *s);
extern SiftScopePairMap *sift_pck2_overlay_pairmap(const SiftScopeSection *s, SiftScopePairMap *edits,
												   const int64 *changed, uint32 nchanged, uint32 hint_nkeys);
extern int64 *sift_pck2_keys_touched(const SiftScopePairMap *pm, const SiftScopeGranSource *src,
									 uint32 lo, uint32 hi, uint32 *n);
extern void sift_pck2_collect_node_ents(const SiftScopeMeta *old, const SiftScopeL1Node *nd,
										const SiftScopePairMap *pm, int64 **ents, uint32 *n, uint32 *cap);

extern void sift_pair_iter_diff(SiftPairIter *old_it, SiftPairIter *new_it,
								SiftPairDiffCb cb, void *cb_arg,
								uint64 *old_pairs, uint64 *new_pairs);

struct SiftScopePool;
struct StringInfoData;

typedef struct SiftPck2Stage
{
	int64		members[SIFT_PAIR_CKPT_V2_BLOCK];
	uint32		run_off[SIFT_PAIR_CKPT_V2_BLOCK + 1];
	uint16		nmembers;
	bool		all_single;
	bool		has_mult;
	int64	   *keys;
	uint64	   *mults;
	uint32		nruns;
	uint32		rcap;
} SiftPck2Stage;

extern bool sift_pck2_read_hdr(const SiftScopeSection *s, SiftPairCkptV2Hdr *h);
extern bool sift_pck2_find_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, int64 member,
								 uint64 *bidx_out, SiftPairBlockV2 *blk_out);
extern void sift_pck2_stage_flush(SiftPck2Stage *st, struct SiftScopePool *pool, struct StringInfoData *buf,
								  SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, bool *any_mult);
extern void sift_pck2_write_assembled(SiftScopeWrite *out, uint64 nmembers, uint64 npairs, bool any_mult,
									  const SiftPairBlockV2 *blocks, uint64 nblocks, struct SiftScopePool *pool);
typedef struct SiftPck2WalkPreaggCtx
{
	const SiftScopePairMap *pm;
	void		(*on_member) (const SiftScopePairMap *pm, int64 m, void *arg);
	void	   *arg;
} SiftPck2WalkPreaggCtx;

static inline void
sift_pck2_walk_preagg_cb(void *vctx, const SiftScopePreaggCell *cell)
{
	SiftPck2WalkPreaggCtx *c = (SiftPck2WalkPreaggCtx *) vctx;

	c->on_member(c->pm, cell->member, c->arg);
}

static inline void
sift_pck2_walk_touched(const SiftScopePairMap *pm, const SiftScopeGranSource *src,
					   uint32 lo, uint32 hi,
					   void (*on_member) (const SiftScopePairMap *pm, int64 m, void *arg),
					   bool (*on_fallback) (const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg),
					   void *arg)
{
	SiftEntHome *runs = NULL;
	MemoryContext gcx = NULL;

	if (lo < hi && src->part_preagg != NULL)
	{
		SiftPck2WalkPreaggCtx pctx = {pm, on_member, arg};

		if (src->part_preagg(src->arg, lo, hi - lo, sift_pck2_walk_preagg_cb, &pctx))
			return;
	}

	for (uint32 g = lo; g < hi; g++)
	{
		SiftScopeGranHead h = {0};

		CHECK_FOR_INTERRUPTS();
		src->head(src->arg, g, &h);
		if (h.nrows == 0)
			continue;
		if (h.member.has_min_max && !sift_spm_range_hits(pm, h.member.min, h.member.max))
			continue;
		if (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)
		{
			on_member(pm, h.member.min, arg);
			continue;
		}
		if (src->runs != NULL)
		{
			uint32		nr;

			if (runs == NULL)
				runs = palloc(sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS);
			nr = src->runs(src->arg, g, runs);
			{
				SIFT_DISJOINT_WALK(run_w, (uint64) nr);

				for (uint32 i = 0; i < nr; i++)
				{
					SIFT_WALK_STEP(run_w);
					on_member(pm, runs[i].entity_id, arg);
				}
			}
		}
		else if (src->rows != NULL)
		{
			SiftScopeRows rows = {0};
			const SiftScopeDictMap *map = NULL;
			MemoryContext prev_cx;
			bool		have_prev = false;
			int64		prev_m = 0;

			if (gcx == NULL)
				gcx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh touched");
			prev_cx = MemoryContextSwitchTo(gcx);
			src->rows(src->arg, g, &rows, &map);
			MemoryContextSwitchTo(prev_cx);
			for (uint32 r = 0; r < rows.n; r++)
			{
				int64		m;

				if (rows.member_null != NULL && rows.member_null[r])
					continue;
				m = rows.member[r];
				if (have_prev && m == prev_m)
					continue;
				have_prev = true;
				prev_m = m;
				on_member(pm, m, arg);
			}
			MemoryContextReset(gcx);
		}
		else if (!on_fallback(pm, h.member.has_min_max, h.member.min, h.member.max, arg))
			break;
	}
	if (runs != NULL)
		pfree(runs);
	if (gcx != NULL)
		MemoryContextDelete(gcx);
}

#endif							/* SIFT_COL_CUBE_PAIR_CKPT_H */
