#ifndef SIFT_COL_F2_CUBE_STREAM_H
#define SIFT_COL_F2_CUBE_STREAM_H

#include "col/f2/cube/meta.h"
#include "col/f2/cube/int.h"
#include "core/memtrack.h"
#include "core/steps.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "core/host.h"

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

struct SiftScopePool;
struct StringInfoData;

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

typedef struct SiftScopeMemberSpan
{
	int64		id;
	uint64		first;
	uint64		end;
} SiftScopeMemberSpan;

struct SiftScopePairProbe
{
	void	   *arg;
#ifdef SIFT_TESTING
	uint64		lookups;
	bool		quiet;
#endif
	uint32		(*lower_bound) (void *arg, int64 member);
	SiftScopeMemberSpan (*member_at) (void *arg, uint32 pos);
	int64		(*key_at) (void *arg, uint32 pos);
	uint32		(*ordinal_at) (void *arg, uint64 pos);
	void		(*close) (void *arg);
	bool		(*lookup_member) (void *arg, int64 member, uint64 *first, uint64 *end);
	bool		(*range_hits) (void *arg, int64 lo, int64 hi);
	void		(*write_pck2) (void *arg, SiftScopeWrite *out);
	SiftScopePairMap *(*materialize) (void *arg);
	void		(*scan_range) (void *arg, int64 lo, int64 hi,
							   void (*cb) (void *ctx, int64 member, int64 key), void *ctx);
	uint32		nsingle;
	bool		repeat;
	bool		has_multi;
	bool		lazy_keys;
	int64		first_multi;
};

struct SiftOptWriters;

/* Per-section inline cap before spilling to LZ4-backed BufFile (2 MiB * <=6 buffered sections <= 12 MiB inline) */
#define SIFT_EMIT_STREAM_POOL_CAP	(2U * 1024U * 1024U)

typedef struct SiftEmitStream SiftEmitStream;

typedef struct SiftEmitStreamStitch
{
	SiftScopeWrite *out;
	uint64		l1_start;
	bool		wide;
	uint32		nrings;
	bool		has_time;
	bool		has_excl;
	SiftScopeWrite *mm_wr;
	SiftScopeWrite *l2_wr;
	SiftScopeWrite *year_wr;
	SiftScopePool *year_desc_pool;
	uint32	   *nyears;
	SiftScopeWrite *day_wr;
	SiftScopePool *day_desc_pool;
	uint32	   *ndays;
	SiftScopeWrite *excl_wr;
	SiftScopePool *excl_key_pool;
	SiftScopePool *excl_year_pool;
	SiftScopePool *excl_month_pool;
	SiftScopePool *excl_db_pool;
	uint32	   *nexcl_keys;
	uint32	   *nexcl_years;
	uint32	   *nexcl_months;
	uint32	   *nexcl_dbs;
	uint32	   *nkeys;
	uint32	   *nnodes;
} SiftEmitStreamStitch;

/* Shared merge driver & key-range stream helper (merge.c / merge_par.c) */
typedef void (*SiftScopeMergeKeysFn) (const SiftScopeMergeJob *job, const uint32 *slice_base,
									  bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg);
typedef void (*SiftScopeMergeMonthsFn) (SiftScopeWrite *out, void *arg);

/* Streams a SiftScopePool sequentially to out and closes it immediately */
extern void sift_scpool_stream_and_close(SiftScopeWrite *out, SiftScopePool *p);

/* Shared emit helpers exported by emit.c */
extern uint64 sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start);

static inline bool
sift_scope_is_native_v3(const SiftScopeMeta *m)
{
	return m != NULL &&
		m->hdr.version == SIFT_SCOPE_META_VER_V3 &&
		(m->hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 &&
		m->part_dir.len >= sizeof(ScopeRootV3);
}

/* Whether id leaves distinct set d of the cube of month (SIFT_SCOPE_NO_MONTH: of every month) of partition part_id (0: of every partition) */
typedef struct SiftDsetGone
{
	bool		(*fn) (const void *arg, uint32 d, int64 id, int32 month, uint64 part_id);
	const void *arg;
} SiftDsetGone;

/* A level-0 slice a kept node still names, written again with the rows it keeps (entry.cube_len bytes) */
typedef struct SiftSliceSwap
{
	uint32		slice_id;
	SiftScopeL0SliceEntry entry;
	char	   *bytes;
} SiftSliceSwap;

struct SiftPartSubCtx;
/* The rows of state g into dst, of the same shape */
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif

/* Key-to-partition route lookup and on-demand partition cube readers */
static inline bool
sift_v3_key_is_part_local(const SiftScopeMeta *m, uint32 key_ord)
{
	return sift_scope_is_native_v3(m) && key_ord < m->hdr.nkeys &&
		(sift_scope_root_at(m, key_ord, &(SiftScopeL2Root) {0})->flags & SIFT_L2_PART_LOCAL) != 0;
}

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

#ifdef SIFT_TESTING
typedef struct SiftScopeOptStreamStats
{
	int64		dset_stream_reads;
	int64		dset_stream_bytes;
	int64		lazy_group_reads;
	int64		lazy_group_bytes;
	int64		dset_packed_bytes;
	int64		lazy_group_packed_bytes;
	int64		fanout_folds;
	int64		membership_spills;
} SiftScopeOptStreamStats;

extern SiftScopeOptStreamStats sift_f2_scope_opt_stats;
#endif

typedef struct SiftOptStreamWriter
{
	uint32		magic;
	uint32		nframes;
	uint32		nrestarts;
	bool		active;
	MemoryContext mcxt;
	uint64		limit;
	SiftScopePoolBudget *budget;
	SiftScopePool payload;
	SiftScopePool restarts;
	SiftScopePool lengths;
	SiftScopeSection base_sec;
	SiftScopeSection base_dir_sec;
	uint32		base_nframes;
	uint32		base_nrestarts;
	uint64		base_pay_len;
	uint64		base_restarts_off;
	uint64		base_lengths_off;
} SiftOptStreamWriter;

typedef struct SiftOptWriters
{
	SiftOptStreamWriter dset;
	SiftOptStreamWriter group;
	const SiftScopeMeta *base_src;
	bool		v2;
} SiftOptWriters;

extern void sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out,
									 SiftScopeSecEntry *dir, uint32 *nsec);
extern bool sift_opt_dir_read_footer(const SiftScopeSection *opt_dir, uint32 expect_magic,
									 SiftScopeOptStreamFooter *ft);

extern bool sift_opt_stream_verify_v2(const SiftScopeSection *pay_sec, const SiftScopeSection *opt_dir,
									  uint32 expect_magic);
extern bool sift_opt_stream_verify_ranges(const SiftScopeSection *dir_sec, const SiftScopeOptStreamFooter *ft,
										  uint64 pay_end, uint64 *off_out);

#endif	/* SIFT_COL_F2_CUBE_STREAM_H */
