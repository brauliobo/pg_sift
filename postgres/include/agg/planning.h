#ifndef SIFT_AGG_PLANNING_H
#define SIFT_AGG_PLANNING_H
extern void (*const sift_vtbl_agg_exec_host[])(void);
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include "agg/vec.h"
#include "core/limits.h"
#if defined(__x86_64__)
#include <emmintrin.h>
#elif defined(__aarch64__) && defined(__ARM_NEON)
#include <arm_neon.h>
#endif
#define SIFT_HT_GROUP_WIDTH		16
#define SIFT_HT_NO_EXT			UINT32_MAX
typedef struct SiftWideKey
{
	uint32		len;
	uint8		bytes[FLEXIBLE_ARRAY_MEMBER];
} SiftWideKey;
typedef union SiftInlineKey16
{
	uint64		u64[2];
	int64		i64[2];
	struct
	{
		union
		{
			SiftWideKey *ref;
			uint64		len;
		};
		uint64		key_nulls;	/* the null flags of up to 64 key columns */
	}			wide;
} SiftInlineKey16;
typedef struct __attribute__((aligned(64))) SiftAggSlot64
{
	uint64		hash64;
	SiftInlineKey16 key;
	uint32		flags;
	uint32		ext_idx;
	union
	{
		int64		i64[4];
		double		f64[4];
		SiftI128	i128[2];
		uint8		raw[32];
	}			agg;
} SiftAggSlot64;
_Static_assert(sizeof(SiftAggSlot64) == 64, "SiftAggSlot64 is one cache line");
typedef struct SiftSaltedHT
{
	uint8	   *ctrl;			/* capacity + SIFT_HT_GROUP_WIDTH bytes: the first group is mirrored at the end, so that a group load never wraps */
	SiftAggSlot64 *slots;
	uint32		capacity;		/* a power of 2 */
	uint32		mask;
	uint32		count;
	uint32		grow_at;
	uint32		lock_at;		/* not 0: the batch upserts (sift_ht_upsert_batch, sift_ht_upsert_wide_lazy) make no group once the table has this many, and return NULL for a key it has not */
	uint32		gen;			/* never 0; changes whenever the slots move or the groups go (growth, clear): what a pointer to a slot was taken at */
	MemoryContext cxt;			/* what the table allocates in, whatever context is current when it grows */
	bool		key_is_wide;
	bool		key_is_text;	/* the wide keys are strings that are equal when their bytes are: made by sift_ht_init_str */
	uint32		ext_stride;		/* 0: no extended state; else a multiple of 16 */
	uint32		ext_dist_off;	/* byte offset in a state block of a SiftDistSet pointer, or SIFT_HT_NO_EXT */
	uint32		ext_used;
	uint32		ext_cap;
	uint8	   *ext_slab;
	uint64		arena_used;
	uint64		arena_cap;
	struct SiftHtChunk *arena;
	bool		inline_ext;
} SiftSaltedHT;
#define sift_ht_match16_scalar ((uint32 (*)(const uint8 *ctrl, uint8 b)) sift_vtbl_agg_exec_host_pg[120])
#define sift_ht_match16 ((uint32 (*)(const uint8 *ctrl, uint8 b)) sift_vtbl_agg_exec_host_pg[119])
#define sift_ht_simd_init ((void (*)(void)) sift_vtbl_agg_exec_host_pg[124])
extern bool sift_ht_use_simd;
#if defined(__x86_64__)
extern bool sift_ht_use_avx2;
extern uint32 sift_ht_next_occupied_avx2(const SiftSaltedHT *ht, uint32 pos);
#endif
#if defined(__x86_64__)
typedef uint32 SiftHtMask;
static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	if (__builtin_expect(sift_ht_use_simd, 1))
		return (uint32) _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_loadu_si128((const __m128i *) ctrl), _mm_set1_epi8((char) b)));
	return sift_ht_match16_scalar(ctrl, b);
}
#define SIFT_HT_MASK_NEXT(m)	((uint32) __builtin_ctz(m))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= (m) - 1)
#elif defined(__aarch64__) && defined(__ARM_NEON)
typedef uint64 SiftHtMask;
static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		const uint8x16_t eq = vceqq_u8(vld1q_u8(ctrl), vdupq_n_u8(b));
		return vget_lane_u64(vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(eq), 4)), 0);
	}
	{
		uint64		m = 0;
		for (int i = 0; i < SIFT_HT_GROUP_WIDTH; i++)
			if (ctrl[i] == b)
				m |= UINT64CONST(0xF) << (4 * i);
		return m;
	}
}
#define SIFT_HT_MASK_NEXT(m)	((uint32) (__builtin_ctzll(m) >> 2))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= ~(UINT64CONST(0xF) << __builtin_ctzll(m)))
#else
typedef uint32 SiftHtMask;
static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	return sift_ht_match16_scalar(ctrl, b);
}
#define SIFT_HT_MASK_NEXT(m)	((uint32) __builtin_ctz(m))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= (m) - 1)
#endif
#define sift_ht_init ((void (*)(SiftSaltedHT *ht, uint32 min_slots)) sift_vtbl_agg_exec_host_pg[117])
#define sift_ht_init_ex ((void (*)(SiftSaltedHT *ht, uint32 min_slots, bool wide_key, uint32 ext_stride, uint32 ext_dist_off)) sift_vtbl_agg_exec_host_pg[118])
extern bool sift_text_bytes_equal(Oid collid);
#define sift_ht_destroy ((void (*)(SiftSaltedHT *ht)) sift_vtbl_agg_exec_host_pg[115])
static inline uint64
sift_ht_bytes(const SiftSaltedHT *ht)
{
	return (uint64) ht->capacity * (sizeof(SiftAggSlot64) + 1) + (uint64) ht->ext_cap * ht->ext_stride + ht->arena_cap;
}
#define sift_ht_shrink_to ((void (*)(SiftSaltedHT *ht, uint32 min_slots)) sift_vtbl_agg_exec_host_pg[123])
#define sift_ht_reserve ((void (*)(SiftSaltedHT *ht, uint32 n)) sift_vtbl_agg_exec_host_pg[122])
#define sift_ht_presize ((void (*)(SiftSaltedHT *ht, uint32 n)) sift_vtbl_agg_exec_host_pg[121])
#define sift_ht_upsert ((SiftAggSlot64 *(*)(SiftSaltedHT *ht, uint64 hash, const SiftInlineKey16 *key, bool *found)) sift_vtbl_agg_exec_host_pg[125])
#define sift_ht_find ((SiftAggSlot64 *(*)(const SiftSaltedHT *ht, uint64 hash, const SiftInlineKey16 *key)) sift_vtbl_agg_exec_host_pg[116])
#define sift_hash_bytes ((uint64 (*)(const void *p, uint32 len)) sift_vtbl_agg_exec_host_pg[114])
static inline uint32
sift_ht_next_occupied(const SiftSaltedHT *ht, uint32 pos)
{
#if defined(__x86_64__)
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		if (pos < ht->capacity)
		{
			const uint32 m = (uint32) _mm_movemask_epi8(_mm_loadu_si128((const __m128i *) (ht->ctrl + pos)));
			if (m != 0)
				return Min(pos + (uint32) __builtin_ctz(m), ht->capacity);
			pos += 16;
			if (__builtin_expect(sift_ht_use_avx2, 1))
				return sift_ht_next_occupied_avx2(ht, pos);
			while (pos < ht->capacity)
			{
				const uint32 m2 = (uint32) _mm_movemask_epi8(_mm_loadu_si128((const __m128i *) (ht->ctrl + pos)));
				if (m2 != 0)
					return Min(pos + (uint32) __builtin_ctz(m2), ht->capacity);
				pos += 16;
			}
		}
		return ht->capacity;
	}
#elif defined(__aarch64__) && defined(__ARM_NEON)
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		while (pos < ht->capacity)
		{
			const uint8x16_t occ = vcltzq_s8(vreinterpretq_s8_u8(vld1q_u8(ht->ctrl + pos)));
			const uint64 m = vget_lane_u64(vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(occ), 4)), 0);
			if (m != 0)
				return Min(pos + (uint32) (__builtin_ctzll(m) >> 2), ht->capacity);
			pos += 16;
		}
		return ht->capacity;
	}
#endif
	while (pos < ht->capacity)
	{
		uint64		w;
		memcpy(&w, ht->ctrl + pos, sizeof(w));
		w &= UINT64CONST(0x8080808080808080);
		if (w != 0)
			return Min(pos + ((uint32) __builtin_ctzll(w) >> 3), ht->capacity);
		pos += 8;
	}
	return ht->capacity;
}
#define SIFT_HT_FOREACH(ht, s) \
	for (uint32 i_ = sift_ht_next_occupied(ht, 0); i_ < (ht)->capacity; i_ = sift_ht_next_occupied(ht, i_ + 1)) \
		if ((s) = &(ht)->slots[i_], true)
static inline uint8 *
sift_ht_ext_idx(const SiftSaltedHT *ht, uint32 idx)
{
	return ht->ext_slab + (size_t) idx * ht->ext_stride;
}
static inline uint8 *
sift_ht_ext(const SiftSaltedHT *ht, const SiftAggSlot64 *s)
{
	return ht->inline_ext ? (uint8 *) s->agg.raw : sift_ht_ext_idx(ht, s->ext_idx);
}
typedef struct SiftRecBuf
{
	uint8	   *p;
	uint32		cap;
} SiftRecBuf;
typedef void (*SiftRecPut) (void *arg, uint64 hash, const uint8 *rec, uint32 len);
struct SiftRecMerge;
typedef struct SiftRadixShape
{
	bool		wide_key;
	bool		inline_ext;
	uint32		ext_stride;
	uint32		ext_dist_off;
	const void *ctx;
	void		(*init) (const struct SiftRadixShape *sh, SiftAggSlot64 *slot, uint8 *ext);
	void		(*merge) (const struct SiftRadixShape *sh, SiftAggSlot64 *dst, uint8 *dst_ext, const SiftAggSlot64 *src, const uint8 *src_ext);
	void		(*flush) (const struct SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *buf, SiftRecPut put, void *arg);
	void		(*merge_rec) (const struct SiftRadixShape *sh, struct SiftRecMerge *m, const uint8 *rec);
	void		(*part_begin) (const struct SiftRadixShape *sh);
	uint64		(*held) (const struct SiftRadixShape *sh);
} SiftRadixShape;
typedef struct SiftRecMerge
{
	const SiftRadixShape *shape;
	SiftSaltedHT *ht;
	uint64		dist_bytes;
	uint8	   *ext_copy;		/* the state block of the record in hand, in storage aligned for the states: a record is aligned to 8 bytes */
} SiftRecMerge;
#define sift_spill_arena_limit() ((uint64) sift_limit(max_wide_alloc_bytes, MaxAllocSize) / 2)
typedef struct SiftGroupSpill SiftGroupSpill;
#define sift_gspill_new ((SiftGroupSpill *(*)(const SiftRadixShape *shape, uint64 buffer_budget)) sift_vtbl_agg_plan_host_pg[307])
#define sift_gspill_put_ht ((void (*)(SiftGroupSpill *sp, const SiftSaltedHT *ht)) sift_vtbl_agg_plan_host_pg[309])
#define sift_gspill_nparts ((uint32 (*)(const SiftGroupSpill *sp)) sift_vtbl_agg_plan_host_pg[308])
typedef struct SiftGroupSpillIter SiftGroupSpillIter;
#define sift_gspill_iter_begin ((SiftGroupSpillIter *(*)(SiftGroupSpill *sp, uint64 budget, bool consume)) sift_vtbl_agg_plan_host_pg[304])
#define sift_gspill_iter_next ((const SiftSaltedHT *(*)(SiftGroupSpillIter *it)) sift_vtbl_agg_plan_host_pg[306])
#define sift_gspill_iter_end ((void (*)(SiftGroupSpillIter *it)) sift_vtbl_agg_plan_host_pg[305])
#define sift_gspill_free ((void (*)(SiftGroupSpill *sp)) sift_vtbl_agg_plan_host_pg[303])
#define SIFT_TWOLEVEL_BITS		8
#define SIFT_TWOLEVEL_BUCKETS	(1U << SIFT_TWOLEVEL_BITS)
#define SIFT_TWOLEVEL_THRESHOLD	98304U	/* ~100K groups auto-conversion threshold */
typedef struct SiftTwoLevelHT
{
	SiftRadixShape shape;
	MemoryContext cxt;
	bool		two_level;
	SiftSaltedHT single;
	SiftSaltedHT buckets[SIFT_TWOLEVEL_BUCKETS];
	bool		bucket_init[SIFT_TWOLEVEL_BUCKETS];
	uint64		bucket_epoch[SIFT_TWOLEVEL_BUCKETS];
	uint64		spilled_mask[SIFT_TWOLEVEL_BUCKETS / 64];
	uint64		epoch;
	uint64		count;
	uint32		evictions;
} SiftTwoLevelHT;
#define sift_tlht_init ((void (*)(SiftTwoLevelHT *tl, const SiftRadixShape *shape, uint32 min_slots)) sift_vtbl_agg_exec_host_pg[178])
#define sift_tlht_convert ((void (*)(SiftTwoLevelHT *tl)) sift_vtbl_agg_exec_host_pg[174])
#define sift_tlht_upsert ((SiftAggSlot64 *(*)(SiftTwoLevelHT *tl, uint64 hash, const SiftInlineKey16 *key, bool *found)) sift_vtbl_agg_exec_host_pg[179])
#define sift_tlht_upsert_batch ((void (*)(SiftTwoLevelHT *tl, const uint64 *hashes, const SiftInlineKey16 *keys, uint32 n, SiftAggSlot64 **slots)) sift_vtbl_agg_exec_host_pg[180])
#define sift_tlht_evict_coldest ((uint32 (*)(SiftTwoLevelHT *tl, SiftGroupSpill *sp, uint64 target_bytes)) sift_vtbl_agg_exec_host_pg[176])
#define sift_tlht_flush_to_spill ((void (*)(SiftTwoLevelHT *tl, SiftGroupSpill *sp, bool only_spilled)) sift_vtbl_agg_exec_host_pg[177])
#define sift_tlht_bytes ((uint64 (*)(const SiftTwoLevelHT *tl)) sift_vtbl_agg_exec_host_pg[173])
#define sift_tlht_destroy ((void (*)(SiftTwoLevelHT *tl)) sift_vtbl_agg_exec_host_pg[175])
static inline void
sift_i128_add(SiftI128 *a, SiftI128 b)
{
	const uint64 lo = a->lo + b.lo;
	a->hi = (int64) ((uint64) a->hi + (uint64) b.hi + (lo < a->lo));
	a->lo = lo;
}
#include "core/compat.h"
#include "core/host.h"
#include "core/span.h"
#include "postgres.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "bm25/query/query.h"
#define SIFT_GSEL_SPARSE_MAX	64
typedef enum SiftGranuleSelKind
{
	SIFT_GSEL_EMPTY = 0,		/* 0 snapshot-qualified rows: skip granule */
	SIFT_GSEL_ALL,				/* all live rows in granule match and are snapshot-qualified */
	SIFT_GSEL_SPARSE_SELECTED,	/* small subset selected: iterate offsets[0..nselected-1] */
	SIFT_GSEL_SPARSE_EXCLUDED,	/* almost all selected: offsets[0..nexcluded-1] are excluded */
	SIFT_GSEL_DENSE_MIXED		/* mixed bitmap: vectorized granule scan */
} SiftGranuleSelKind;
typedef struct SiftGranuleSel
{
	SiftGranuleSelKind kind;
	uint32		nrows;			/* total rows in granule */
	uint32		nselected;		/* snapshot-qualified selected rows */
	uint32		nexcluded;		/* nrows - nselected */
	bool		snapshot_exact;	/* visibility decided without per-row heap checks */
	bool		scope_covered;	/* scope membership covers all selected rows */
	bool		pred_covered;	/* structured predicates decided without maybe bits */
	bool		text_covered;	/* text postings cover all rows (or no text filter) */
	bool		derived_covered;/* derived preagg/cube can answer this granule directly */
	uint16		offsets[SIFT_GSEL_SPARSE_MAX];
} SiftGranuleSel;
typedef enum SiftHybridDir
{
	SIFT_HYB_NONE = 0,					/* the standard plan wins */
	SIFT_HYB_COL_TO_BM25,
	SIFT_HYB_BM25_TO_COL,
	SIFT_HYB_ADAPTIVE,					/* a parameter leaves the selectivities unknown: the executor takes the cheaper direction (sift_hybrid_pick) once the query is bound; never a direction of a run */
	SIFT_HYB_OR							/* the query is ORed with structured quals: their rows, then the matches they do not take; not a direction of a run */
} SiftHybridDir;
typedef enum SiftHybridHost
{
	SIFT_HYB_HOST_COL = 0,				/* a sift_col index on a heap: the heap decides visibility and may hold HOT chains */
	SIFT_HYB_HOST_TABLE					/* a sift_table: the store decides visibility and hands a row over by the TID of its HOT chain's root, as its indexes do */
} SiftHybridHost;
typedef struct SiftHybridEst
{
	SiftHybridHost host;
	double		rows;					/* live rows */
	double		granules;				/* granules of the store */
	double		col_granules;			/* granules the skip index leaves for the structured quals (granules when unknown) */
	double		heap_fetch;				/* cost of the random heap fetch of one hit (a cold fraction of random_page_cost): what the visibility of a row costs (of a sift_table SIFT_TABLE_VET_OPS: its store decides it) */
	double		row_fetch;				/* cost of giving one hit as a row: the heap fetch, or the fetch of the row of a sift_table by its TID */
	double		sel_col;				/* rows the structured quals keep, from the skip index and the statistics */
	double		sel_bm25;				/* rows the query matches, from the dictionaries' document frequencies */
	double		postings;				/* the postings of the query's terms, which the text scan walks for all of its matches */
	double		limit;					/* LIMIT of a ranked scan, 0 without */
	double		hit_budget;				/* bytes of work_mem the ranked search may hold for the hits no LIMIT bounds, 0 for any */
	bool		ranked;					/* ORDER BY score */
	bool		has_col_quals;			/* the store decides structured quals: it decodes their columns on the rows it reads */
	bool		covered;				/* the store holds every column the query reads */
	double		sel_acl;				/* rows the semi join of a tenant's key set lets through (1 without one); part of sel_col */
	bool		has_residual;			/* a qual the store does not decide stays for the heap */
	bool		agg_mode;				/* the rows are folded into groups, not returned in score order */
	bool		reads_score;			/* sift.score is read; without it or ranked the text scan is the unordered bitmap evaluation, which scores nothing */
	bool		probeable;				/* a plan of the standard kind can reach the rows through an index on the key set of the tenant's EXISTS (a custom plan: the set is known) */
	double		probe_rows;				/* ... and the keys of the set it probes */
	double		bm25_dict_cost;			/* the text index's dictionary lookups, which every direction and the standard plan pay */
	double		allvisfrac;				/* fraction of the heap's pages that are all-visible: the rows of those pages need no heap check */
	double		heap_blocks;			/* blocks of the heap's pages that the ranker scores one at a time (SIFT_BLK_PAGES) */
	bool		wide_scan;				/* Format 2.1 expanded covered scan (partitions, joins, multi-@@> without structured quals) */
} SiftHybridEst;
typedef struct SiftHybridCosts
{
	double		col_to_bm25;			/* DBL_MAX when the direction does not apply */
	double		bm25_to_col;
	double		standard;				/* the ranked scan with a residual filter and a heap fetch per hit */
} SiftHybridCosts;
extern bool sift_hybrid_beats(double cost, const SiftHybridCosts *costs);
extern SiftHybridDir sift_hybrid_choose(const SiftHybridEst *est, SiftHybridCosts *costs);
typedef struct SiftHybridStats
{
	SiftHybridDir dir;
	SiftHybridHost host;
	uint64		chunks;					/* bridges built */
	uint64		bridge_tids;			/* TIDs of exact pages, over the chunks */
	uint64		pages_exact;			/* heap pages the bridges hold exactly and whole */
	uint64		pages_lossy;
	uint64		granules_seen;
	uint64		granules_skipped;		/* by the bridge, before any column was read */
	uint64		granules_empty;			/* per-granule selection: Empty after visibility/predicate composition */
	uint64		granules_all;			/* per-granule selection: All */
	uint64		granules_sparse_sel;	/* per-granule selection: Sparse selected */
	uint64		granules_sparse_excl;	/* per-granule selection: Sparse excluded */
	uint64		granules_dense;			/* per-granule selection: Dense mixed */
	uint64		rows_probed;			/* rows of the surviving granules looked up in the bridge */
	uint64		rows_emitted;
	uint64		bridge_rejects;			/* A: hits of the ranked search that are in no page of the bridge */
	uint64		lossy_rechecks;			/* A: hits on a lossy page, decided by the heap */
	uint64		zero_heap_rows;			/* A: hits accepted without a heap fetch */
	uint64		heap_verifies;
	Size		peak_bytes;				/* the largest bridge */
	bool		point;					/* A: at most SIFT_TIDB_POINT_MAX exact TIDs, read one by one */
	bool		empty;					/* A: no TID, the text scan never ran */
} SiftHybridStats;
typedef struct SiftHybridBatch
{
	const uint64 *tid;
	const uint64 *live;
	const float4 *score;				/* B: the score of the row's hit */
	const uint64 *maybe;				/* rows of live the stored values could not decide: the heap's row decides them (NULL: none) */
	int			n;
	uint16		part_slot;				/* where the row is in the store: the row locator of a TID */
	uint32		local_g;
	bool		exact_vis;				/* the store decided visibility of every row of the batch */
	bool		(*vm_trusted) (void *arg);	/* not exact_vis: asked once after the visibility map was read for the rows of the batch, whether what it said holds (NULL: always) */
	void	   *vm_arg;
	const void *cols;					/* the store's own decoded columns of the batch, handed to the sink as they are */
	const SiftGranuleSel *sel;			/* common per-granule snapshot-qualified selection (NULL if unclassified) */
} SiftHybridBatch;
typedef void (*SiftHybridSink) (void *arg, const SiftHybridBatch *batch);
typedef struct SiftHybridStore
{
	SiftHybridHost host;
	bool		hot_chains;				/* the heap may hold HOT chains */
	bool		exact_quals;			/* the store decides every structured qual itself */
	void	   *arg;
	void		(*scan_quals) (void *arg, SiftHybridSink sink, void *sink_arg);
	void		(*scan_bridge) (void *arg, const SiftTidBridge *br, SiftHybridSink sink, void *sink_arg, SiftHybridStats *stats);
} SiftHybridStore;
typedef bool (*SiftHybridHeapCheck) (void *arg, SiftKey key, bool quals);
typedef void (*SiftHybridBatchCheck) (void *arg, const SiftHybridBatch *b, uint64 *live);
typedef bool (*SiftHybridHitFn) (void *arg, SiftKey *key, float4 *score);
typedef bool (*SiftHybridPageFn) (void *arg, BlockNumber *blk, uint64 *offmask);
extern const SiftHybridHeapCheck sift_ap_hyb_vetted_later;
extern const SiftHybridHeapCheck sift_ap_hyb_heap_chk;
extern const SiftHybridBatchCheck sift_ap_hyb_vis_batch;
extern const SiftHybridHitFn sift_ap_hyb_next_hit;
extern const SiftHybridHitFn sift_ap_hyb_next_cand;
extern const SiftHybridPageFn sift_ap_hyb_match_pages;
extern const SiftHybridHitFn sift_ap_hyb_par_hit;
extern const SiftHybridSink sift_ap_hyb_fold_sink;
extern const SiftHybridPageFn sift_ap_hyb_iter_page;
extern const SiftHybridSink sift_ap_hyb_row_sink;
extern const SiftHybridSink sift_ap_hyb_or_scan;
extern const SiftHybridSink sift_ap_hyb_or_agg;
extern SiftHybridSink sift_ap_hyb_sink_of(void *sink);
extern bool (*const sift_ap_hyb_agg_recheck) (void *arg, uint64 key);
extern bool (*const sift_ap_hyb_par_sb) (void *arg, uint32 *lo, uint32 *hi);
extern text *(*const sift_ap_hyb_index_text) (void *arg);
extern bool (*const sift_ap_hyb_ver_a) (void *arg, ItemPointer tid, bool dirty, text **doc);
extern bool (*const sift_ap_hyb_ver_b) (void *arg, ItemPointer tid, bool dirty, text **doc);
extern bool (*const sift_ap_hyb_ver_pt) (void *arg, ItemPointer tid, bool dirty, text **doc);
extern bool (*const sift_ap_hyb_ver_rest) (void *arg, ItemPointer tid, bool dirty, text **doc);
typedef struct SiftHybridRun
{
	SiftHybridDir dir;
	const SiftHybridStore *store;
	MemoryContext mcxt;
	Size		budget;
	SiftTidBridge *br;
	SiftHybridStats stats;
	bool		exact_vis;				/* A: every batch was */
	bool		exact_quals;			/* A: the store decided every qual of every row it handed over */
	bool		zero_heap;				/* A: a hit on an exact page needs no heap fetch */
	bool		scores;					/* B: the bridge keeps the scores */
	uint64		chunk_hits;				/* B: hits a chunk takes */
	int64		limit;					/* B: rows the consumer wants, 0 without: it bounds the first chunk */
	SiftHybridHeapCheck heap_check;
	SiftHybridBatchCheck batch_check;
	void	   *check_arg;
} SiftHybridRun;
extern SiftHybridRun *sift_hybrid_begin(MemoryContext parent, SiftHybridDir dir, const SiftHybridStore *store, Size budget_bytes, SiftHybridHeapCheck heap_check, void *check_arg);
extern void sift_hybrid_end(SiftHybridRun *run);
extern const SiftTidBridge *sift_hybrid_a_bridge(SiftHybridRun *run, bool want_rowloc, bool plan_recheck);
extern bool sift_hybrid_a_accept(SiftHybridRun *run, SiftKey key);
extern bool sift_hybrid_b_chunk(SiftHybridRun *run, SiftHybridHitFn next, void *arg, bool with_scores);
extern bool sift_hybrid_b_chunk_pages(SiftHybridRun *run, SiftHybridPageFn next, void *arg);
extern void sift_hybrid_b_emit(SiftHybridRun *run, SiftHybridSink sink, void *sink_arg);
extern const char *sift_hybrid_dir_name(SiftHybridDir dir);
extern PlannedStmt *sift_hybrid_plan_base(SIFT_PLANNER_PARAMS);
typedef struct SiftMatchKeys
{
	SiftMatchIter *it;
	SiftPageMatch pm;
	int			word;
} SiftMatchKeys;
#define sift_match_page_next ((bool (*)(SiftPageMatch *pm, int *word, SiftKey *key)) sift_vtbl_agg_plan_host_pg[325])
extern PGDLLIMPORT const CustomScanMethods sift_hybrid_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_hybrid_agg_plan_methods;
typedef struct SiftAggInSet
{
	int			slot;			/* the column of the input */
	int			n;				/* the distinct values */
	const int64 *vals;			/* ... ascending */
	int64		vmin;			/* vals[0] and vals[n - 1] (n = 0: an empty range) */
	int64		vmax;
	uint64	   *bloom;			/* 2 bits of one word a value */
	uint32		bloom_mask;		/* the words - 1 */
	int64	   *table;			/* open-addressed, a half full at most; SIFT_AGG_INSET_EMPTY marks a free slot */
	uint32		table_mask;
	bool		has_empty;		/* the value that marks a free slot is in the set */
} SiftAggInSet;
#define sift_agg_inset_index ((void (*)(MemoryContext keep, SiftAggInSet *s)) sift_vtbl_agg_plan_host_pg[126])
#define sift_agg_inset_filter ((uint16 (*)(const SiftAggInSet *s, const SiftVec *col, uint16 n, uint64 *out, uint16 left)) sift_vtbl_agg_exec_host_pg[30])
#include "catalog/pg_type_d.h"
#include "access/attnum.h"
#include "nodes/execnodes.h"
#include "core/runtime.h"
typedef enum SiftAggClass
{
	SAGG_C_NONE = 0,
	SAGG_C_I32,					/* int2, int4, date */
	SAGG_C_I64,					/* int8, timestamp, timestamptz */
	SAGG_C_F64,					/* float4, float8 */
	SAGG_C_BOOL,
	SAGG_C_TEXT,					/* text, varchar */
	SAGG_C_DATUM					/* arbitrary PostgreSQL type decoded into SVEC_DATUM */
} SiftAggClass;
#define SIFT_AGG_SCORE_ATTNO		(-1)
#define SIFT_AGG_FOUND_ATTNO(c)	(-2 - (c))
static inline int
sift_agg_attno_found(int attno)
{
	return attno <= SIFT_AGG_FOUND_ATTNO(0) ? SIFT_AGG_FOUND_ATTNO(0) - attno : -1;
}
#define SIFT_AGG_JLEAF_VATT		(1 << 14)
#define SIFT_AGG_JVIRT_VATT		(3 << 13)
#define SIFT_AGG_JVIRT_SPAN		1024
#define SIFT_AGG_JTYPE_VATT		SIFT_AGG_JVIRT_VATT
#define SIFT_AGG_JTEXT_VATT		(SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JF8_VATT		(SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JB_VATT			(SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JPRES_VATT		(SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JHELD_VATT		(SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JINT_VATT		(SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JMEMBER_VATT	(SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN)
static inline bool
sift_agg_vatt_is_json(int attno)
{
	return attno >= SIFT_AGG_JVIRT_VATT;
}
static inline bool
sift_agg_vatt_is_member(int attno)
{
	return attno >= SIFT_AGG_JMEMBER_VATT;
}
static inline int
sift_agg_member_vatt(int jmember, bool jsonb_cast)
{
	return SIFT_AGG_JMEMBER_VATT + 2 * (jmember - 1) + jsonb_cast;
}
static inline int
sift_agg_vatt_leaf(int attno)
{
	return (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
}
static inline bool
sift_agg_vatt_is_presence(int attno)
{
	return attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN;
}
static inline bool
sift_agg_vatt_is_type(int attno)
{
	return (attno >= SIFT_AGG_JTYPE_VATT && attno < SIFT_AGG_JTEXT_VATT) || sift_agg_vatt_is_presence(attno);
}
static inline bool
sift_agg_vatt_raises(int attno)
{
	return (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT;
}
static inline bool
sift_agg_vatt_is_int_cast(int attno)
{
	return attno >= SIFT_AGG_JINT_VATT && attno < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
}
static inline int
sift_agg_jvatt_base(bool jtype, bool jint, Oid typid)
{
	if (jtype)
		return typid == BOOLOID ? SIFT_AGG_JPRES_VATT : SIFT_AGG_JTYPE_VATT;
	if (jint)
		return SIFT_AGG_JINT_VATT;
	return typid == FLOAT8OID || typid == FLOAT4OID ? SIFT_AGG_JF8_VATT : typid == BOOLOID ? SIFT_AGG_JB_VATT : typid == INT8OID ? SIFT_AGG_JHELD_VATT : SIFT_AGG_JTEXT_VATT;
}
#define SIFT_AGG_MAX_COLS	256
#define SIFT_AGG_MAX_MASKS	SIFT_VEXPR_MAX_MASKS
typedef struct SiftAggInCol
{
	AttrNumber	attno;			/* of the index, 1-based, as SiftAggCol.attno */
	Oid			typid;
	SiftVecType type;
	int16		scale;
	uint8		prec;
	const List *path;			/* attno is a jsonb document's leaf (SIFT_AGG_JLEAF_VATT + its leaf), the column the float8 of the member these keys lead to: the document's heap row gives it when the leaf cannot */
	const Const *numeric_match; /* attno is a float8 leaf or map member tested for jsonb_eq with an exact integer constant */
	bool		jsonb_cast;		/* attno is a key's leaf read as (doc -> 'key')::float8 (SiftAggCol.jsonb_cast): a value the leaf cannot hold is cast from its jsonb, not from its `->>` text */
	bool		jint;			/* attno is a key's integer leaf read as an integer cast (SiftAggCol.jint); false for JHELD containment integer read */
} SiftAggInCol;
static inline SiftVec
sift_agg_in_vec(const SiftAggInCol *ic, void *data, uint64 *valid, uint64 *nan, uint16 n, int16 typlen, bool typbyval)
{
	const bool	datum = ic->type == SVEC_DATUM;
	return (SiftVec) {.data = data,.valid = valid,.nan = nan,.len = n,.dense = true,.type = ic->type,.scale = ic->scale,
		.typid = datum ? ic->typid : InvalidOid,.typlen = datum ? typlen : 0,.typbyval = datum && typbyval};
}
typedef struct SiftAggInMask
{
	AttrNumber	attno;
	char	   *key;			/* NULL: the boolean column itself */
} SiftAggInMask;
struct SiftSipFilter;
struct SiftSipStats;
typedef struct SiftSourceParState
{
	const void *refs;			/* nrefs pointer-free format refs (ref_bytes stride each) */
	uint32		nrefs;
	uint32		ref_bytes;
	const uint64 *staged_dead;	/* leader transaction's staged dead row addresses */
	uint32		nstaged;
	uint64	   *next_unit;		/* atomic cursor in DSM: next logical granule index to claim */
} SiftSourceParState;
typedef struct SiftAggInput
{
	Oid			indexoid;		/* the table when is_table: its attributes are the columns, as the attributes of an index are */
	bool		is_table;
	int			nkeys;			/* the columns of the index: the attribute of the table each holds, 0 for an expression; the attributes of a table (keys is not used) */
	AttrNumber	keys[INDEX_MAX_KEYS];
	int			ncols;
	SiftAggInCol col[SIFT_AGG_MAX_COLS];
	int			nmasks;
	SiftAggInMask mask[SIFT_AGG_MAX_MASKS];
	EState	   *estate;			/* the execution the program runs in (the values of PARAM_EXEC): NULL while a path is made */
	const AttrNumber *part_att;	/* a table read as a partition that numbers its columns otherwise (SiftAggRelSource.part_att): its attribute for each attribute the program names; NULL: the same */
	const struct SiftSipFilter *sip;	/* runtime join filter for Layer A granule pruning; NULL: none */
	int			sip_slot;		/* column slot in col[] carrying the join key */
	struct SiftSipStats *sip_stats;	/* optional granule probe/prune counters */
	const SiftSourceParState *par;	/* parallel unit plan & atomic cursor in DSM; NULL: serial */
} SiftAggInput;
typedef struct SiftAggBatch
{
	uint16		n;
	const SiftVec *col;
	const SiftVexprMaskIn *masks;
	const uint64 *mask;			/* the rows taken, NULL: all n */
	const uint64 *tag;			/* a number per row that names it to fetch (a row id of the source), NULL when the operator reads no other column */
	const uint64 *const *raises;	/* of each column, the rows taken whose value the cast of the statement raises for (NULL: none of the column); NULL: no column raises. The operator raises
									 * one of them (SiftAggSource.raise) for a row PostgreSQL casts the value of */
} SiftAggBatch;
typedef struct SiftAggSource SiftAggSource;
typedef struct SiftAggVexpr SiftAggVexpr;
typedef struct SiftAggGranCounts
{
	uint64		read;
	uint64		pruned_zone;
	uint64		pruned_skip;
	uint64		pruned_search;	/* the units none of whose rows is in the match set of the scan's bridge (SiftAggScanStats.grans_pruned_search) */
	uint64		bridge_rows;	/* the rows of the units read that the bridge keeps */
	uint64		rows;
	uint64		vetted;
	uint64		log_vetted;
	uint64		reread;			/* the rows whose value the leaves cannot hold, read again from the heap row */
	uint64		point_rows;		/* the rows a point directory named for a key (SiftAggScanStats.point_rows) */
} SiftAggGranCounts;
struct SiftAggSource
{
	bool		(*next) (SiftAggSource *s, SiftAggBatch *out);
	void		(*skip) (SiftAggSource *s, const int64 *part_key, const bool *part_nulls);
	bool		(*fetch) (SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (SiftAggSource *s);
	void		(*raise) (SiftAggSource *s, int col, uint64 tag);
	void		(*granules) (SiftAggSource *s, SiftAggGranCounts *out);
};
#define sift_agg_vexpr_filter ((uint16 (*)(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *b, uint64 *out)) sift_vtbl_agg_plan_host_pg[271])
extern SiftAggVexpr *sift_agg_vexpr_dup(MemoryContext cx, const SiftAggVexpr *quals);
extern void sift_agg_vexpr_cover(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b);
typedef struct SiftBatchIter
{
	const SiftBatchSel *bs;
	uint32		i;
	uint32		word;
	uint64		bits;
} SiftBatchIter;
static inline bool
sift_vec_nan_at(const SiftVec *v, uint32 r)
{
	return v->nan != NULL && ((v->nan[r >> 6] >> (r & 63)) & 1);
}
typedef struct SiftBytes
{
	MemoryContext cx;
	uint8	   *buf;
	uint32		len;
	uint32		cap;
} SiftBytes;
typedef struct SiftHugeBytes
{
	MemoryContext cx;
	uint8	   *buf;
	Size		len;
	Size		cap;
} SiftHugeBytes;
static inline uint8 *
sift_hbytes_room(SiftHugeBytes *b, Size more)
{
	const Size	need = b->len + more;
	if (need < b->len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("byte buffer size overflow"),
						errhint("Use shorter or fewer key and value columns.")));
	if (need > b->cap)
	{
		Size		ncap = b->cap >= 1024 ? b->cap : 1024;
		while (ncap < need)
			ncap = ncap <= SIZE_MAX / 2 ? ncap * 2 : need;
		b->cap = ncap;
		if (b->buf == NULL)
			b->buf = MemoryContextAllocExtended(b->cx, b->cap, MCXT_ALLOC_HUGE);
		else
			b->buf = repalloc_extended(b->buf, b->cap, MCXT_ALLOC_HUGE);
	}
	return b->buf != NULL ? b->buf + b->len : NULL;
}
extern PGDLLIMPORT const CustomPathMethods sift_agg_asof_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_first_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_group_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_join_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_push_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_scope_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_sip_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_stream_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_topn_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_two_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_window_path_methods;
extern bool sift_is_agg_scan(const CustomScan *cs);
extern bool sift_is_agg_family_scan(const CustomScan *cs);
extern bool sift_is_agg_scan_excl_join_filter(const CustomScan *cs);
extern bool sift_is_scope_scan(const CustomScan *cs);
extern bool sift_has_agg_spec(const CustomScan *cs);
#define SIFT_AGG_ARM_SINGLE		"single"
#define SIFT_AGG_ARM_TWO_LEVEL	"two_level"
#define SIFT_AGG_REFUSALS(X) \
	X(OTHER, "other", "the shape is not one the aggregate pushdown proves, and no more specific reason is recorded", 0, 0, "Try a simpler form of the statement (one table, a plain GROUP BY) to find the part that is refused, and report the statement if it should be accepted.") \
	X(NO_SOURCE, "no_source", "no sift_col index or sift_table covers the table", 0, 1, "Create a columnar index: CREATE INDEX ON <table> USING sift_col (<filter_and_group_cols>);") \
	X(WHERE, "where", "a condition of the WHERE or ON clause is not one the scan can test", 0, 0, "Test a column of the index with a comparison, IN, BETWEEN, LIKE or IS NULL, or add the column or expression the condition reads to the sift_col index.") \
	X(AGGREGATE, "aggregate", "an aggregate, or its FILTER, DISTINCT or ORDER BY, is not one the scan computes", 0, 0, "Use aggregates supported by SiftAgg (see docs/AGG.md) without the unsupported clause, or compute the remaining aggregates in an outer query.") \
	X(KEY, "key", "a GROUP BY key, a grouping set or an output of the statement is not one the scan computes", 0, 0, "Group by columns of the index or expressions of them (date_trunc, date_bin, arithmetic), and compute the other outputs in an outer query.") \
	X(JSONB, "jsonb", "the statement reads both the JSON type and the value of a key, and the leaf of the key cannot hold the values of the other types its type test leaves out", 0, 0, "Test the type in the WHERE clause (jsonb_typeof(doc -> 'k') = 'number'), whose scan keys drop the other rows before the value is read.") \
	X(JSON_ORDER, "json_order", "a cast of a JSON value that can raise would run for a row the normal plan tests first and drops", 0, 0, "Guard the cast with a type test of the same key (jsonb_typeof(doc -> 'k') = 'number'), or declare the path with the type it is cast to.") \
	X(FORMAT, "format", "the format of the index or sift_table lacks a capability the statement needs", 0, 0, "Rebuild the index or sift_table in the current format (REINDEX, VACUUM FULL), or compute the part the detail names in an outer query.") \
	X(SCOPE, "scope", "a join to the scope relation of a scope index is not one the scope read proves equal to the join: the join runs as written", 0, 0, "Join the scope relation by its declared member column to the declared column of the table, bind its scope key with an equality or an IN list of constants or parameters, and read no other column of it; the detail names what differs.") \
	X(TOPN_SHAPE, "topn_shape", "the ORDER BY with LIMIT is not over the scanned table's columns with a condition the scan tests", 0, 0, "ORDER BY columns of the scanned table with a WHERE filter the scan tests, followed by LIMIT; compute DISTINCT, set operations and windows that are not aggregates over the whole set in an outer query.") \
	X(COST, "cost", "the normal plan is estimated cheaper than the scan", 0, 1, "None needed, the normal plan is estimated cheaper (compare scan_cost vs normal_cost); run ANALYZE <table> if row estimates are stale.") \
	X(JOIN, "join", "the statement joins more tables than the scan looks up, or joins them in a way it does not", 0, 0, "Join the fact table to at most 16 small tables, each on equalities of its keys, or aggregate the rest of the join in an outer query.") \
	X(TWO_ARMS, "two_arms", "the arms of the two level aggregate are not UNION ALL branches of aggregates over one scan, each grouped by a unique row id", 0, 0, "Write the arms as UNION ALL branches of aggregates over one scan, each grouped by a unique row id.") \
	X(WINDOW_FIRST, "window_first", "the first rows of each group, asked with a window function (rn = 1, rn <= N), are not the one window of a sub-select the scan computes", 0, 0, "Ask the first rows of each group with one window (row_number(), rank() or dense_rank() OVER (PARTITION BY .. ORDER BY ..)) in the sub-select, and compute the others in an outer query.") \
	X(PREDICATE, "predicate", "the query does not imply the predicate of the derived or base index", 0, 0, "Include the partial index predicate in the query's WHERE clause, or build an index that covers the rows requested.") \
	X(UNLINKED, "unlinked", "the derived index has no usable stored parts for its base", 0, 0, "Run sift.maintain on the derived index to populate or refresh it.") \
	X(DETACHED, "detached", "the derived index has no usable columnar base", 0, 0, "Create or identify a covering Format 2 sift_col index, bind it with ALTER INDEX SET (base = ...), and run sift.maintain.") \
	X(STALE, "stale", "the stored parts belong to an earlier base or index definition", 0, 0, "Run sift.maintain on the derived index to rebuild its stored parts.") \
	X(SERIALIZABLE, "serializable", "the stored summary cannot cover the scan under SERIALIZABLE", 0, 1, "Keep SERIALIZABLE to use the regular plan, or use READ COMMITTED if the query can use that isolation level.") \
	X(TRACKING_UNSEALED, "tracking_unsealed", "the base index has no current delete tracking seal", 0, 1, "Enable track_changes on the base index and run sift.maintain on it.") \
	X(SNAPSHOT, "snapshot", "the stored summary is unavailable to this snapshot", 0, 1, "Start a new transaction to use a newer snapshot.") \
	X(STAGED, "staged", "the stored summary cannot cover this transaction's staged writes", 0, 1, "Commit the writes before reading the stored summary.") \
	X(DERIVED_SHAPE, "derived_shape", "the query does not match the stored order, grouping, measures or lookup keys", 0, 0, "Inspect the index definition and use its ordering, grouping, measures or lookup keys, or build a derived index for the query.") \
	X(NO_MATCHING_CUBE, "no_matching_cube", "no stored cube covers the requested window or grain", 0, 1, "Add a derived summary matching the query window or grain.") \
	X(GROUP_MEMORY, "group_memory", "the groups do not fit the memory of a hash aggregate, and the spill of their partial states makes the scan dearer than the normal plan", 0, 1, "None needed, the normal plan spills for less; raise work_mem or hash_mem_multiplier to hold the groups in memory.")
typedef enum AggRefusal
{
	AGG_REFUSE_NONE = 0,
#define AGG_REFUSAL_ID(id, slug, text, limit, by_design, action) AGG_REFUSE_##id,
	SIFT_AGG_REFUSALS(AGG_REFUSAL_ID)
#undef AGG_REFUSAL_ID
	AGG_REFUSE_COUNT
} AggRefusal;
extern const char *sift_agg_limit_name(int lim);
typedef struct SiftRefusalCandidate
{
	Oid			indexoid;
	Oid			amoid;
	int			cube_ordinal;	/* -1 when not applicable */
	double		coverage;		/* < 0 when not applicable, else [0.0, 1.0] (effective dim/calendar coverage) */
	double		linked_ratio;	/* < 0 when not applicable, else [0.0, 1.0] (linked_rows / rows) */
} SiftRefusalCandidate;
typedef struct SiftRefusalNote
{
	const char *arm;
	const char *slug;
	const char *reason;
	const char *candidate;
	Oid			candidate_oid;
	const char *candidate_name;
	const char *candidate_am;
	int			cube_ordinal;
	double		scan_cost;
	double		normal_cost;
	double		coverage;
	double		linked_ratio;
} SiftRefusalNote;
extern void sift_agg_arm_used(int level, const char *arm);
extern double sift_agg_normal_cost(const RelOptInfo *rel, double k);
typedef enum SiftAggRefusalCat
{
	SAGG_RCAT_SHAPE = 0,
	SAGG_RCAT_EVAL_ORDER,
	SAGG_RCAT_BUDGET,
	SAGG_RCAT_CHILD_UNAVAIL
} SiftAggRefusalCat;
extern void sift_agg_arm_candidate_priced(const char *arm, const SiftRefusalCandidate *cand, double scan, double normal);
extern void sift_agg_arm_candidate_refused(const char *arm, const SiftRefusalCandidate *cand, AggRefusal why, const char *detail, bool of_shape);
extern void *sift_agg_arms_save(void);
extern void sift_agg_arms_restore(void *saved, const char *cost_arm, unsigned propagate_mask, double scan_cost, double normal_cost);
#define sift_agg_arms_noted ((bool (*)(void)) sift_vtbl_agg_plan_host_pg[20])
extern bool sift_explain_refusals;
extern void agg_explain_begin(void);
#define agg_refusals_begin ((void (*)(void)) sift_vtbl_agg_plan_host_pg[9])
struct PlannedStmt;
#define agg_explain_planned ((void (*)(const struct PlannedStmt *ps)) sift_vtbl_agg_plan_host_pg[1])
extern List *agg_explain_take(void);
extern void sift_agg_note_preagg_used(Oid index_oid);
#define SIFT_SIP_EXACT_MAX		64
#define SIFT_SIP_MAX_FPR		0.30
#define SIFT_SIP_FLAG_READY			(UINT32_C(1) << 0)	/* finalized: every other flag is valid */
#define SIFT_SIP_FLAG_EMPTY			(UINT32_C(1) << 1)	/* no key: nothing joins */
#define SIFT_SIP_FLAG_HAS_RANGE		(UINT32_C(1) << 2)	/* min_key and max_key hold the keys (an integer or date key, not a hash only) */
#define SIFT_SIP_FLAG_HAS_EXACT		(UINT32_C(1) << 3)	/* exact_keys is every distinct key, sorted */
#define SIFT_SIP_FLAG_HAS_BLOOM		(UINT32_C(1) << 4)	/* the blocks are probed */
typedef struct SiftSipFilter
{
	uint32		state_flags;	/* atomic */
	SiftVecType key_type;		/* SVEC_I32, SVEC_I64, SVEC_STRVIEW, or SVEC_DATUM (uuid): integers sign-extended */
	uint16		n_exact;
	bool		exact_open;		/* every key so far is in exact_keys */
	bool		hash_only;		/* a hash was inserted: the keys have no range and no exact set */
	int64		min_key;		/* INT64_MAX and INT64_MIN until a key is inserted */
	int64		max_key;
	int64		exact_keys[SIFT_SIP_EXACT_MAX];
	uint32		n_blocks;		/* a power of 2, SIFT_SIP_MIN_BLOCKS up to the size allowed */
	uint64		n_inserted;		/* the rows of the build side that were inserted, distinct or not */
} SiftSipFilter;
#define SIFT_SIP_HDR_BYTES		TYPEALIGN(SIFT_SBBF_BLOCK_BYTES, sizeof(SiftSipFilter))
static inline SiftSbbfBlock *
sift_sip_blocks(const SiftSipFilter *sip)
{
	return (SiftSbbfBlock *) ((char *) sip + SIFT_SIP_HDR_BYTES);
}
typedef struct SiftSipStats
{
	uint64		granules_probed;
	uint64		granules_pruned;
	uint64		rows_in;
	uint64		rows_out;
} SiftSipStats;
#define sift_sip_budget_for_kb ((uint64 (*)(uint64 work_mem_kb)) sift_vtbl_agg_exec_host[13])
static inline uint64
sift_sip_budget_bytes(void)
{
	return sift_sip_budget_for_kb((uint64) work_mem);
}
#define sift_sip_create ((SiftSipFilter *(*)(MemoryContext cxt, SiftVecType key_type, uint64 est_ndv, uint64 max_bytes)) sift_vtbl_agg_exec_host[14])
#define sift_sip_free ((void (*)(SiftSipFilter *sip)) sift_vtbl_agg_exec_host[17])
#define sift_sip_insert_i64 ((void (*)(SiftSipFilter *sip, int64 key)) sift_vtbl_agg_exec_host[18])
#define sift_sip_finalize ((void (*)(SiftSipFilter *sip)) sift_vtbl_agg_exec_host[15])
#define sift_sip_merge_atomic ((void (*)(SiftSipFilter *dst, const SiftSipFilter *src)) sift_vtbl_agg_exec_host[19])
static inline uint32
sift_sip_flags(const SiftSipFilter *sip)
{
	return __atomic_load_n(&sip->state_flags, __ATOMIC_ACQUIRE);
}
static inline bool
sift_sip_is_empty(const SiftSipFilter *sip)
{
	const uint32 f = sift_sip_flags(sip);
	return (f & SIFT_SIP_FLAG_READY) && (f & SIFT_SIP_FLAG_EMPTY);
}
#define sift_sip_probe_granule ((bool (*)(const SiftSipFilter *sip, int64 zmin, int64 zmax, SiftSipStats *st)) sift_vtbl_agg_exec_host[20])
#define sift_sip_probe_vec ((uint16 (*)(const SiftSipFilter *sip, const SiftVec *keys, uint64 *io_mask, SiftSipStats *st)) sift_vtbl_agg_exec_host[21])
typedef struct SiftSipProbeState
{
	SiftSipStats stats;
	double		ewma_hit_rate;	/* the share of the rows that passed, in [0, 1] */
	uint32		batches_probed;
	uint32		granules_skipped_probe;	/* the granules run with the probe stopped */
	uint32		auto_disables;
	uint32		auto_reenables;
	uint32		reprobe_in;		/* the rows of the granule that looks again, and the ones that passed */
	uint32		reprobe_out;
	bool		vec_disabled;
	bool		reprobing;
	SiftAdaptOp *op;			/* the conjunct of the scan's pipeline that stands for the probe, told when it is stopped; NULL if none */
} SiftSipProbeState;
#define sift_sip_probe_vec_adapt ((uint16 (*)(const SiftSipFilter *sip, SiftSipProbeState *ps, const SiftVec *keys, uint64 *io_mask)) sift_vtbl_agg_exec_host[22])
#define sift_sip_adapt_granule_end ((void (*)(SiftSipProbeState *ps)) sift_vtbl_agg_exec_host[12])
#define sift_sip_fpr ((double (*)(const SiftSipFilter *sip)) sift_vtbl_agg_exec_host[16])
extern bool sift_refuse_notice;
extern bool sift_refuse_count;
#endif /* SIFT_AGG_PLANNING_H */
