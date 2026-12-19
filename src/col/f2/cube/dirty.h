/*
 * col/f2/cube/dirty.h - the keys a refresh builds again: those whose pairs changed and those whose members lost rows (included by cube/meta.h).
 */
#ifndef SIFT_COL_CUBE_DIRTY_H
#define SIFT_COL_CUBE_DIRTY_H

/* A granule (global index) where rows of a member changed */
typedef struct SiftScopeRowHit
{
	int64		member;
	uint32		granule;
} SiftScopeRowHit;

/* By member, then granule */
typedef struct SiftScopeRowHits
{
	SiftScopeRowHit *v;
	uint32		n;
	uint32		cap;
} SiftScopeRowHits;

extern int	sift_scope_row_hit_cmp(const void *a, const void *b);

/* The keys whose members differ between two snapshots of the pairs (ascending, palloc'd; the count is returned): the keys to refresh */
extern uint32 sift_spm_diff_keys(const SiftScopePairMap *a, const SiftScopePairMap *b, int64 **keys);
/* The same keys with their changed members, one entry for each key ascending */
extern uint32 sift_spm_diff(const SiftScopePairMap *a, const SiftScopePairMap *b, SiftScopeDirty **dirty);

/* The keys of old whose summary may hold one of the members, or whose pairs in pm now list one, each with the members that may touch it: the dirty set of a refresh */
extern uint32 sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out);
extern uint32 sift_scope_dirty_rows(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm,
								   const SiftScopeRowHit *held, uint32 nh, bool whole, SiftScopeDirty **out);
/* The granules of held (by member) of each of the n dirty keys, ascending and distinct, at out[off[k] .. off[k + 1]); palloc'd */
extern uint32 *sift_scope_held_granules(const SiftScopeRowHits *held, const SiftScopeDirty *dirty, uint32 n, uint32 **off);
/* The first of n elements of size bytes, sorted by the int64 member they start with, whose member is not below member */
extern uint32 sift_scope_member_lower(const void *v, size_t size, uint32 n, int64 member);

#endif
