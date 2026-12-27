/*
 * col/f2/cube/mpost.h - partition-local physical member postings (SEC_SCOPE_MEMBER_POSTINGS, 0x0420).
 */
#ifndef SIFT_COL_CUBE_MPOST_H
#define SIFT_COL_CUBE_MPOST_H

#include "core/memtrack.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"

typedef struct SiftMpostCoarse
{
	uint64		part_id;
	int64		member_lo;
	int64		member_hi;
} SiftMpostCoarse;

typedef struct SiftMpostAcc
{
	bool		active;
	SiftScopeSort recs;
	SiftMpostCoarse *coarse;
	uint32		ncoarse;
	uint32		ccap;
	uint64		rec_limit;
	SiftScopePoolBudget *budget;
	MemoryContext mcxt;
} SiftMpostAcc;

typedef void (*SiftMpostHitCb) (void *arg, int64 member, uint32 gidx);

extern void sift_mpost_init(SiftMpostAcc *a, MemoryContext mcxt, SiftScopePoolBudget *budget);
extern void sift_mpost_close(SiftMpostAcc *a);
extern void sift_mpost_note(SiftMpostAcc *a, uint64 part_id, int64 member, uint32 gidx);

extern void sift_mpost_finish_ver(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
								  const uint64 *part_ids, uint32 nparts, bool use_v2,
								  SiftScopePool *out_pool, SiftScopeSection *out_sec);
extern void sift_mpost_finish(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
							  const uint64 *part_ids, uint32 nparts,
							  SiftScopePool *out_pool, SiftScopeSection *out_sec);

extern bool sift_mpost_check(const SiftScopeSection *s);

extern bool sift_mpost_merge_sources(const SiftScopeMergeJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec);
extern bool sift_mpost_refresh_merge(const SiftScopeMeta *old, const SiftScopeMeta *fresh,
									 const SiftRefreshJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec);

/*
 * Looks up sorted unique dirty members in old->member_postings.
 * Returns false on malformed postings without setting covered[] or invoking cb.
 * Sets covered[e] = true only after validating all matched partitions cleanly.
 */
extern bool sift_mpost_lookup_parts(const SiftScopeMeta *old, const SiftScopePartMapEntry *parts,
									const uint64 *part_ids, uint32 nparts,
									const int64 *sorted_members, uint32 nmembers,
									bool *covered, SiftMpostHitCb cb, void *cb_arg);

#endif							/* SIFT_COL_CUBE_MPOST_H */
