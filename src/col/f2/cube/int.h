#ifndef SIFT_COL_SCOPE_INT_H
#define SIFT_COL_SCOPE_INT_H
#include "col/f2/scope/ffi.h"
#include <math.h>
#include "storage/buffile.h"
#include "core/cmp.h"
#include "col/f2/cube/meta.h"
extern void sift_scube_widen(SiftScopeCubeAcc *a, const SiftScopeShape *to);
/* the bytes of one key, as the final writer takes them: the root, its level-1 nodes with their pool blocks, the rings, the month map, the level-2 block */
typedef struct SiftKeyNodeRec
{
	SiftScopeL1Node node;
	const char *block;			/* ref_off .. the end of the month directory, one run of the source pool */
	uint32		block_len;
	uint64		block_off;		/* offset in the source pool or section */
	const SiftScopeMeta *from;
	uint32		from_ord;	/* the object the block is in, when it came from one (a refresh): its refs are read there */
	const SiftScopeSection *sec;	/* non-NULL when block bytes are read from a spilled pool section */
} SiftKeyNodeRec;
typedef struct SiftKeyExcl
{
	SiftScopeCubeAcc all;
	SiftScopeYearTable years;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	uint64		ring_excl_mask[SIFT_SCOPE_TOPK_RINGS_CAP];
} SiftKeyExcl;
#define SIFT_SCOPE_POOL_INLINE	(16 * 1024 * 1024)
typedef struct SiftScopePoolRef
{
	uint64		off;
	uint64		len;
	uint64		owned_off;
	SiftScopeSection source;
} SiftScopePoolRef;
typedef struct SiftScopePool
{
	MemoryContext mcxt;
	StringInfoData bytes;
	uint64		len;
	uint64		limit;
	uint64		owned_len;
	SiftScopePoolBudget *shared;
	uint64		shared_held;
	const void *borrow_source;
	SiftScopePoolRef *refs;
	uint32		nrefs;
	uint32		cap_refs;
	SiftScopeSpill spill;
} SiftScopePool;
typedef struct SiftScopeSort
{
	SiftScopePool pool[2];
	MemoryContext cx;
	SiftScopePoolBudget *budget;
	int			(*cmp) (const void *, const void *);
	char	   *items;
	uint32		size;
	uint32		cap;
	uint32		max_cap;
	uint32		n;
	uint32		runs;
	uint32		active;
	bool		unique;
} SiftScopeSort;
/* The blocks of blk bytes a spill of a pool of limit bytes reads back at once beside its write buffer and its file's buffer */
extern void sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit);
extern void sift_scpool_write_cb(void *arg, const void *bytes, uint64 len);
extern void sift_scpool_read(void *arg, uint64 off, uint64 len, void *dst);
/* A spilled pool that takes no more bytes writes its last block and keeps no write buffer: it is only read from now on */
extern void sift_scpool_close(SiftScopePool *p);
typedef struct SiftScopePartSource
{
	uint32		nparts;
	uint32		granules;
	uint64		max_gen;
	uint64		active_gen;
	uint64		active_part_id;
	bool		multi_part_ids;
	void	   *arg;
	void		(*write) (void *arg, SiftScopeWrite *out);
	void		(*write_owners) (void *arg, SiftScopeWrite *out);
} SiftScopePartSource;
typedef struct SiftScopeDict SiftScopeDict;
typedef struct SiftEmit
{
	SiftScopeMetaHeader hdr;
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeBaseBins *base_bins;
	const SiftScopeListMeasures *list_meas;
	const struct SiftScopeAbsorbed *absorbed;
	const SiftScopeDimDesc *dim_desc;
	uint16		ndims_meta;
	const SiftScopeRollupDef *rollup_def;
	uint8		nrollups_meta;
	const SiftScopePartMapEntry *parts;
	SiftScopeSection l0;		/* the level-0 blob pool and the entries, as the builder or the old object hold them */
	const SiftScopeL0SliceEntry *l0_entries;
	SiftScopeSection l0_entries_sec;
	bool		l0_entries_untimed;
	bool		legacy_f2;
	bool		opt_stream_v2;
	bool		no_opt_streams;
	uint32		l0_nentries;
	SiftScopeSection dict;
	const SiftScopeDict *dict_src;
	const char *route;			/* SEC_SCOPE_ENT_ROUTE body: none when route_len is 0 */
	uint64		route_len;
	SiftScopeSection route_parts;
	bool		route_merge;
	SiftScopeSection route_a;
	SiftScopeSection route_b;
	const SiftScopeSection *route_union;	/* the routes of objects of disjoint granules, written as one */
	uint32		route_nunion;
	uint64		route_max_gen;
	const uint64 *retired_gens;
	uint32		nretired_gens;
	const SiftScopePairMap *pairs;
	SiftScopeSection pair_ckpt_v2;
	SiftScopeSection member_postings;
	SiftScopeSection entity_month;
	const uint64 *part_owners;
	const uint32 *part_phys_first;
	SiftScopeSection part_contrib;
	SiftScopeSection list_cube;
	const SiftScopePartSource *source;
} SiftEmit;
typedef struct SiftPatchedPartContrib
{
	uint64 part_id;
	char *bytes;
	uint32 len;
} SiftPatchedPartContrib;
typedef struct SiftCubeKeyPlan
{
	int64		key;
	const SiftScopeL2Root *old;
	SiftScopeL2Root old_root;	/* NULL: the key is new */
	uint32		old_ord;
	bool		from_overlay;	/* true: old / old_ord live in old->delta_overlay */
	bool	   *dirty_node;		/* for each node of old: it goes */
	uint64	   *dirty_refs;		/* for each node of old: bit q set if ref q goes */
	SiftKeyNodeRec *patched_nodes;
	uint32	   *drop;			/* ascending: the granules of the nodes that go */
	uint32	   *dead_slices;
	uint32	   *mask;			/* ascending: the granules of the rebuild (the drop list, and the granules that hold a member that came in) */
	uint32		ndrop, ndead, nmask, kept_len;
	uint64	   *taken;			/* ascending: the rows (granule << 16 | row) the kept nodes no longer count, whose ring entries go */
	struct SiftSliceSwap *slices;	/* the slices of the granules of those rows, written again */
	uint32		ntaken, nslices;
	SiftScopeCubeAcc *kept_cube;
	SiftScopeMonthTable *kept_months;
	SiftScopeDayTable *kept_days;
	SiftKeyExcl *kept_excl;
	uint64		kept_off;		/* the kept tables in the kept pool of the job, until the key loop reads them back */
	uint64	   *rebuilt_parts;	/* sorted unique base partition ids dropped/rebuilt for this key */
	uint32		nrebuilt_parts, npatched_pcontrib;
	SiftPatchedPartContrib *patched_pcontrib;
} SiftCubeKeyPlan;
typedef struct SiftRefreshJob
{
	const SiftScopeMeta *old;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *sub;		/* the pairs of the keys of plans that have any */
	const SiftScopePairMap *pairs;
	SiftCubeKeyPlan *plans;			/* ascending by key */
	uint32		nplans;
	SiftScopePartMapEntry *parts;	/* the part map of the result: retired parts have part_gen 0, new parts follow */
	uint64	   *part_ids;		/* base partition id per part when old is partition-aligned (NULL on legacy) */
	uint32	   *part_phys_first;	/* physical_first per part when old is v3 (NULL when all 0) */
	uint32	   *base_order;		/* the indexes of parts ascending by base granule (set by sift_refresh_run) */
	uint32		nparts;
	uint32		total_granules;
	uint64		max_part_gen;
	uint32		all_lo;			/* the granules every key of plans takes in the rebuild, besides its own mask: [all_lo, all_hi) */
	uint32		all_hi;
	const uint32 *pass;			/* ascending: the granules the rebuild passes over */
	uint32		npass;
	const uint64 *retired_gens;
	uint32		nretired_gens;
	int64	   *changed;		/* ascending: the members whose pairs the refresh changes */
	uint32		nchanged;
	uint64	   *dirty_part_ids;	/* sorted unique base partition ids being rebuilt (NULL on legacy) */
	uint32		ndirty_part_ids;
	uint64		sub_granules;
	uint32		new_l0_slices;	/* new L0 slices allocated by in-place membership patches, starting at old->hdr.nl0_slices */
	SiftScopePool kept;			/* the kept tables of plans, charged to the pool budget of spec and spilled past it */
#ifdef SIFT_TESTING
	uint64		exact_posting_hit_granules, granules_after_part_expand, granules_after_key_expand, em_repair_rows;
#endif
} SiftRefreshJob;
typedef SiftScopeGranRef (*SiftJoinRefFn) (void *arg, SiftScopeGranRef ref);
/* Writes a level-2 block into blk (the cubes of the key, then the month directory) and sets the offsets of root; the block is its own run of bytes, offsets from its start */
struct SiftOptWriters;
extern void sift_scope_write_flat(void *arg, const void *bytes, uint64 n);
extern void sift_scope_stream_range(SiftScopeWrite *out, const SiftScopeSection *section, uint64 off, uint64 len);
struct SiftScopeDict
{
	uint32		n;
	uint32		cap;
	char	  **str;
	uint32	   *len;
	uint32	   *slot;			/* open addressing: code + 1, 0 empty */
	uint32		nslot;
	MemoryContext mcxt;
};
/* dayblock.c */
extern bool sift_test_scope_force_dense;
extern void sift_dayblock_pack_month(uint32 key_ord, int32 month_id, const SiftScopeDayTable *dt, uint32 start, uint32 nentries,
									 SiftScopeWrite *out, uint64 base, SiftScopeDayBlockEntry *entry);
/* Each day d of want_mask the block holds into day[shift + d] (merged into it when has[shift + d]), the block decompressed once */
extern bool sift_dayblock_unpack_to_table(const char *bytes, const SiftScopeDayBlockEntry *entry, SiftScopeDayTable *dst);
extern void sift_l1_days_write(const SiftScopeDayTable *days, StringInfo out);
extern bool sift_l1_days_read(const char *bytes, uint32 len, SiftScopeDayTable *dst);
extern void sift_l1_excl_write(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days, StringInfo out);
extern bool sift_l1_excl_read(const char *bytes, uint32 len, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days);
typedef struct SiftEntityMonthAcc SiftEntityMonthAcc;
#ifdef SIFT_TESTING
typedef struct SiftScopeProjEmTestStats
{
	int64		non_member_payload_decodes;
	int64		member_first_skips;
	int64		em_post_sparse_cube_reads;
	int64		em_sparse_drops;
	int64		em_slot_cache_hits;
} SiftScopeProjEmTestStats;
extern SiftScopeProjEmTestStats sift_f2_scope_proj_em_stats;
#endif
#define SIFT_EM_MIN_BUDGET ((Size) (64 * 1024))
extern SiftEntityMonthAcc *sift_em_begin(MemoryContext mcxt, SiftScopeShape shape, const double (*bin_cut)[2], Size budget, uint64 nrows);
extern void sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src);
extern bool sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out);
extern void sift_em_merge_sections(const SiftScopeSection *secs, uint32 nsecs, SiftScopeWrite *out);
extern uint32 sift_em_nentries(const SiftScopeSection *sec);
#ifdef SIFT_TESTING
static inline void
sift_scope_internal_rebuild(SiftScopeBuildStats *stats, const char *reason)
{
	if (stats)
	{
		stats->internal_full_rebuilds++;
		stats->internal_rebuild_reason = reason;
	}
}
#endif
typedef struct EmKey
{
	int64		entity_id;
	uint64		part_id;
	int32		month_id;
	uint8		is_excl;
} EmKey;
typedef struct EmSlotHdr
{
	EmKey		k;
	uint64		row_count;
	int64		time_min, time_max;
	uint32		time_nn, time_min_cnt, time_max_cnt;
	SiftMeasMask skip_mask;
	SiftMeasMask bin_mask;
	uint32		day_mask;
	uint32		dim_slot : 30;
	uint32		has_time : 1;
	uint32		day_unknown : 1;
	uint32		pad_dm;
} EmSlotHdr;
StaticAssertDecl(sizeof(EmSlotHdr) % 8 == 0, "EmSlotHdr 8-byte aligned");
#include "core/cachebudget.h"
#include "core/sift.h"
#include "core/bounds.h"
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
typedef void (*SiftScopeMergeKeysFn) (const SiftScopeMergeJob *job, const uint32 *slice_base,
									  bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg);
typedef void (*SiftScopeMergeMonthsFn) (SiftScopeWrite *out, void *arg);
extern void sift_scpool_stream_and_close(SiftScopeWrite *out, SiftScopePool *p);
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
typedef struct SiftDsetGone
{
	bool		(*fn) (const void *arg, uint32 d, int64 id, int32 month, uint64 part_id);
	const void *arg;
} SiftDsetGone;
typedef struct SiftSliceSwap
{
	uint32		slice_id;
	SiftScopeL0SliceEntry entry;
	char	   *bytes;
} SiftSliceSwap;
struct SiftPartSubCtx;
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif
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
#endif							/* SIFT_COL_SCOPE_INT_H */
