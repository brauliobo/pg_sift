/*
 * col/f2/cube/pair_ckpt.h - compact PairCheckpointV2 (SEC_SCOPE_PAIR_CKPT_V2, 0x041F)
 * and O(1)-RAM streaming pair iterators & merge-diff.
 */
#ifndef SIFT_COL_CUBE_PAIR_CKPT_H
#define SIFT_COL_CUBE_PAIR_CKPT_H

#include "col/f2/cube/meta.h"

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

static inline bool
sift_scope_has_member_keys(const SiftScopeMeta *m)
{
	return m->pair_ckpt_v2.len > 0 || m->member_keys.len > 0;
}

extern bool sift_pck2_check(const SiftScopeSection *s);
extern bool sift_pck2_exact(const SiftScopeSection *s);
extern uint32 sift_pck2_lookup(const SiftScopeSection *s, int64 member, int64 *keys, uint32 max);
extern void sift_pck2_write_iter(SiftScopeWrite *out, SiftPairIter *it, MemoryContext mcxt, uint64 pool_limit);
extern void sift_pck2_write_pairs(SiftScopeWrite *out, const SiftScopePairMap *pm);

extern SiftPairIter *sift_pck2_iter_open(const SiftScopeSection *s);
extern SiftPairIter *sift_ent_route_iter_open(const SiftScopeSection *s);
extern SiftPairIter *sift_spm_iter_open(const SiftScopePairMap *pm);
extern SiftPairIter *sift_scope_member_iter_open(const SiftScopeMeta *m);

extern SiftScopePairMap *sift_pck2_pairmap(const SiftScopeSection *s);

extern void sift_pair_iter_diff(SiftPairIter *old_it, SiftPairIter *new_it,
								SiftPairDiffCb cb, void *cb_arg,
								uint64 *old_pairs, uint64 *new_pairs);

#endif							/* SIFT_COL_CUBE_PAIR_CKPT_H */
