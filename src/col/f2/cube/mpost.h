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

typedef struct SiftMpostRec
{
	uint64		part_id;
	int64		member;
	uint32		gidx;
	uint32		pad;
} SiftMpostRec;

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
extern void sift_mpost_close_files(SiftMpostAcc *a, void (*close_file) (BufFile *volatile *));
extern void sift_mpost_note(SiftMpostAcc *a, uint64 part_id, int64 member, uint32 gidx);
extern void sift_mpost_note_coarse(SiftMpostAcc *a, uint64 part_id, int64 lo, int64 hi);
extern void sift_mpost_note_granule(SiftMpostAcc *a, uint64 part_id, uint32 gidx,
									const SiftScopeGranHead *h, const SiftScopeGranSource *src,
									const SiftHomeSet *homes, MemoryContext caller);
extern void sift_mpost_note_rows(SiftMpostAcc *a, uint64 part_id, uint32 gidx,
								 const int64 *members, const uint8 *member_null, uint32 n,
								 const SiftScopeGranHead *h);

extern void sift_mpost_finish_ver(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
								  const uint64 *part_ids, uint32 nparts, bool use_v2,
								  SiftScopePool *out_pool, SiftScopeSection *out_sec);
extern void sift_mpost_finish(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
							  const uint64 *part_ids, uint32 nparts,
							  SiftScopePool *out_pool, SiftScopeSection *out_sec);
extern void sift_mpost_finish_source(SiftMpostAcc *a, const SiftScopePartSource *src,
									 const SiftScopePartMapEntry *parts, const uint64 *part_ids,
									 uint32 nparts, SiftScopePool *out_pool, SiftScopeSection *out_sec);

typedef enum SiftMpostLookupStatus
{
	SIFT_MPOST_ABSENT = 0,
	SIFT_MPOST_FOUND = 1,
	SIFT_MPOST_CORRUPT = 2
} SiftMpostLookupStatus;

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

typedef struct SiftMpostSpan
{
	uint32		global_base;
	uint32		local_base;
	uint32		ngranules;
} SiftMpostSpan;

typedef struct SiftMpostLayout
{
	uint64		part_id;
	uint64		gen_hash;
	uint32		ngranules;
	SiftMpostSpan *spans;
	uint32		nspans;
} SiftMpostLayout;

typedef struct SiftMpostWriter
{
	SiftMemberPostPart *parts;
	uint32		nparts;
	uint32		pcap;
	SiftMemberPostBlock *blocks;
	uint32		nblocks;
	uint32		bcap;
	SiftScopePool data;
	bool		use_v2;
} SiftMpostWriter;

static inline bool
sift_mpost_write_v2(void)
{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
	return sift_format_version >= SIFT_F2_FMT_2_4;
#else
	return true;
#endif
}

extern void sift_mpost_build_layout(uint64 part_id, const SiftScopePartMapEntry *parts, const uint64 *part_ids,
									uint32 nparts, SiftMpostLayout *pl);
extern bool sift_mpost_local_to_global(const SiftMpostLayout *pl, uint32 lg, uint32 *global_out);
extern void sift_mpost_mw_init(SiftMpostWriter *w, MemoryContext mcxt, uint64 pool_limit, SiftScopePoolBudget *budget);
extern void sift_mpost_mw_serialize(SiftMpostWriter *w, SiftScopePool *out_pool, SiftScopeSection *out_sec);
extern void sift_mpost_mw_close(SiftMpostWriter *w);

static inline void
sift_mpost_mw_push_block(SiftMpostWriter *w, int64 first_member, const char *bytes, uint32 len, uint16 nmem)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_mw_push_block_visits, count));
	SiftMemberPostBlock blk = {first_member, w->data.len, len, nmem, 0};

	if (len > 0)
		sift_scpool_append(&w->data, bytes, len);
	if (w->nblocks == w->bcap)
		w->blocks = sift_scope_grow_array(w->blocks, &w->bcap, sizeof(*w->blocks), "member posting blocks");
	w->blocks[w->nblocks++] = blk;
}

static inline uint32
sift_mpost_collect_pids(const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts, uint64 **out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_collect_pids_visits, count));
	uint64	   *ids = palloc(sizeof(uint64) * Max(nparts, 1));
	uint32		n = 0;

	for (uint32 e = 0; e < nparts; e++)
		if (parts[e].part_gen != 0 && parts[e].ngranules > 0)
			ids[n++] = part_ids != NULL ? part_ids[e] : 0;
	*out = ids;
	return sift_u64_sort_dedup(ids, n);
}

#endif							/* SIFT_COL_CUBE_MPOST_H */
