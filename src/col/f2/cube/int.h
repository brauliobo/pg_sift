/*
 * col/f2/cube/int.h - what the files of col/f2/cube/ share: the ring and month-map accumulators of a build, and the final writer of the object.
 * Private to col/f2/cube/. Portable.
 */
#ifndef SIFT_COL_SCOPE_INT_H
#define SIFT_COL_SCOPE_INT_H
#include "col/f2/scope/spill.h"
#include <math.h>
#include "storage/buffile.h"
#include "core/cmp.h"
#include "col/f2/cube/meta.h"
#include "col/f2/cube/extrema.h"
#include "col/f2/cube/leaf_f8.h"

/* dim.c: the group tables of a cube; every reader in key order calls sift_sdim_sort first */
typedef void (*SiftGroupFn) (const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk);
typedef struct SiftScopeSubLoss
{
	SiftMeasMask leaves;
	SiftMeasMask groups;
	uint32		dsets;
	SiftMeasMask float_leaves;
	SiftMeasMask float_groups;
	bool		time_lost;
} SiftScopeSubLoss;

extern void sift_scube_widen(SiftScopeCubeAcc *a, const SiftScopeShape *to);

/* The order of the object a builder's parts end up in, where its rings break ties of time: by the rank of the part of a granule, then by granule */
typedef struct SiftTopKOrder
{
	uint32	   *base;			/* the first granule of each part, ascending */
	uint32	   *rank;			/* of each part */
	uint32		nparts;
	uint32		cap;
} SiftTopKOrder;

/* the ring of a key under construction: a min-heap of the newest depth rows (0: SIFT_SCOPE_TOPK_CAP), its array grown 4, 16, depth as the key gets rows */
typedef struct SiftTopKHeap
{
	uint32		n;
	uint32		cap;
	uint32		depth;
	bool		dropped;		/* a row went by that the heap did not keep */
	bool		invalid;		/* ring was bypassed (e.g. sibling preagg part rollup): empty and partial */
	uint64		excl_bits;
	SiftScopeNewest *e;
	const SiftTopKOrder *order; /* NULL: ties of time by granule */
} SiftTopKHeap;

typedef struct SiftMonthMapEntry
{
	int32		month_id;
	uint32		n;
	uint32		cap;
	uint32	   *ord;
} SiftMonthMapEntry;

typedef struct SiftMonthMapAcc
{
	uint32		n;
	uint32		cap;
	uint32		last;			/* the entry the last add hit */
	bool		unsorted;		/* e is append-only and indexed by ht until sift_mmap_write */
	uint32	   *ht;
	uint32		ht_cap;
	SiftMonthMapEntry *e;		/* ascending month_id unless unsorted */
} SiftMonthMapAcc;

/* remap: the final ordinal of each arrival ordinal (NULL: the same) */
typedef struct SiftArrivalRange
{
	uint32		first;
	uint32		final;
} SiftArrivalRange;

/* A key stores its month map for several granules, or for one whose months its level-2 cells miss (rows an excl leaf takes out) */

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

typedef struct SiftKeyRec
{
	SiftScopeL2Root root;
	SiftKeyNodeRec *nodes;
	uint32		nnodes;
	const char *topk;
	bool		topk_wide;		/* the entries at topk are of the wide ring */
	const char *monthmap;
	const SiftScopeMeta *from;
	uint32		from_ord;
	SiftScopeSection l2section;
	const char *l2block;		/* the level-2 cubes of the key, one run of the source pool (SIFT_L2_SINGLE_L1: none) */
	uint32		l2block_len;
	uint32		l2block_off;
	SiftScopeYearTable *l2_years;
	SiftScopeDayTable *l2_days;
	SiftKeyExcl *excl;			/* lazily heap-allocated only when excluded rows exist */
} SiftKeyRec;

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

extern void sift_scsort_put(SiftScopeSort *s, const void *record);
extern SiftScopeSection sift_scsort_finish(SiftScopeSort *s);

/* A pool is read at random, a record at a time: each read decompresses a block */
#define SIFT_SCOPE_POOL_BLK	(8 * 1024)

extern void sift_scpool_init_entries(SiftScopePool *p, MemoryContext parent);
/* The blocks of blk bytes a spill of a pool of limit bytes reads back at once beside its write buffer and its file's buffer */
extern void sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit);
/* A pool whose spill has blocks of blk bytes, nslots of them kept decompressed (sift_scope_spill_init_blk; sift_scpool_init takes the defaults) */
extern void sift_scpool_append(SiftScopePool *p, const void *data, uint64 len);
extern bool sift_scpool_copy_blocks(SiftScopePool *p, SiftScopeSpill *src, uint64 off, uint64 len);
extern void sift_scpool_write_cb(void *arg, const void *bytes, uint64 len);
extern void sift_scpool_read(void *arg, uint64 off, uint64 len, void *dst);
/* A spilled pool that takes no more bytes writes its last block and keeps no write buffer: it is only read from now on */
extern void sift_scpool_close(SiftScopePool *p);
/* sift_scpool_close in a PG_CATCH after sift_error_take (core/tempfile.h) */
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

typedef struct SiftEntRoutePartRec
{
	int64		entity_id;
	int64		home;
	uint64		part_gen;
} SiftEntRoutePartRec;

static inline Size
sift_scope_l0_entry_bytes(bool untimed)
{
	return untimed ? offsetof(SiftScopeL0SliceEntry, time_min) : sizeof(SiftScopeL0SliceEntry);
}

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

extern void sift_emit_parts(SiftEmit *em, const SiftScopePartSource *source, const SiftScopePartMapEntry *parts, uint32 n);

/* What a build of a clustered scope keeps of the entity runs: those of the granule in hand, and (clustered by primary key) the homes of every entity so far */
typedef struct SiftHomeSet
{
	SiftEntHome *runs;
	uint32		nruns;
	SiftScopeSort parts;
} SiftHomeSet;

/* Reads the runs of granule gidx (a granule of one entity and one key is its own run, read from its zones; else the source is called in the context caller) */
/* Notes the homes of the runs in hand for the route */
/*
 * How the entities of the runs in hand fit the key ord of the pair map, the one their rows are stored under (UINT32_MAX: that key is not in the
 * pair map). A mapping edit moves an entity without moving its rows, so the stored key does not say who owns a granule any more:
 * SIFT_HOMES_OTHER: an entity has a key besides ord (the granule is cut for that key); SIFT_HOMES_LACK: an entity does not have ord (the granule
 * is not whole for ord and every key is cut from its rows).
 */
#define SIFT_HOMES_OTHER	1
#define SIFT_HOMES_LACK		2

/*
 * A refresh: the keys of plans get the nodes that hold a changed member (or a retired granule) built again, the others are copied.
 * What is known of a key before the rebuild: which of its old nodes go, the granules those nodes held (ring entries on them go), the level-0
 * slices they named (dead now), and the granules the rebuild takes.
 */
typedef struct SiftPatchedPartContrib { uint64 part_id; char *bytes; uint32 len; } SiftPatchedPartContrib;

typedef struct SiftKeyPlan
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
} SiftKeyPlan;

static inline const SiftScopeMeta *
sift_plan_resolve_old(const SiftScopeMeta *old, int64 key, SiftScopeL2Root *buf, uint32 *ord, bool *from_ov)
{
	const SiftScopeL2Root *r;

	if (old->delta_overlay != NULL && (r = sift_scope_l2_find_ord(old->delta_overlay, key, buf, ord)) != NULL)
		return (*buf = *r, *from_ov = true, old->delta_overlay);
	*from_ov = false;
	if ((r = sift_scope_l2_find_ord(old, key, buf, ord)) != NULL)
		return (*buf = *r, old);
	return NULL;
}

typedef struct SiftRefreshJob
{
	const SiftScopeMeta *old;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *sub;		/* the pairs of the keys of plans that have any */
	const SiftScopePairMap *pairs;
	SiftKeyPlan *plans;			/* ascending by key */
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

/* join.c: one key of a new object from the nodes of the key in several objects */
typedef struct SiftJoinSrc
{
	const SiftScopeMeta *meta;
	const SiftScopeL2Root *root;	/* the key in meta, NULL: the key is not there */
	uint32		root_ord;		/* ordinal of root in meta, or UINT32_MAX to resolve via sift_scope_root_ordinal */
	const bool *dirty_node;		/* for each node of root: it goes (NULL: none goes) */
	const uint64 *dirty_refs;
	const SiftKeyNodeRec *patched_nodes;
	const SiftScopeCubeAcc *kept_cube;
	const SiftScopeMonthTable *kept_months;
	const SiftScopeDayTable *kept_days;
	const SiftKeyExcl *kept_excl;
	const uint32 *drop;			/* ascending: the granules whose ring entries go */
	const uint64 *taken;		/* ascending: the rows (granule << 16 | row) whose ring entries go */
	uint32		ndrop, ntaken;
	uint32		gidx_shift;		/* the granules of meta are this much further in the result */
	const SiftPartGidxMap *part_gidx_map;	/* optional per-part non-contiguous remap (NULL: use gidx_shift) */
	uint32		npart_gidx_map;
	uint32		slice_base;		/* and its level-0 slices */
} SiftJoinSrc;

typedef SiftScopeGranRef (*SiftJoinRefFn) (void *arg, SiftScopeGranRef ref);

/* Decodes the nodes that go of a plan: fills drop and dead_slices */
typedef struct SiftScopeGranRange { uint32 lo, hi; } SiftScopeGranRange;

typedef struct SiftKeySubState
{
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	SiftKeyExcl *excl;
	bool		has_time;
	bool		dual_excl;
	bool		null_filt;
	SiftScopeShape shape;
	SiftScopeShape l1_sh;
} SiftKeySubState;

struct SiftEmitStream;

/* A max-heap over key ordinals 0..nkeys by size[ordinal] (the owner updates size, then calls set); top is UINT32_MAX when it is empty */
typedef struct SiftMaxHeap
{
	uint32		n;
	uint32		cap;
	uint32	   *ord;
	uint32	   *pos;
	const Size *size;
	uint64		cmps;			/* comparisons so far: the cost of the moves, to show they are logarithmic */
} SiftMaxHeap;

/* Writes a level-2 block into blk (the cubes of the key, then the month directory) and sets the offsets of root; the block is its own run of bytes, offsets from its start */
struct SiftOptWriters;
extern uint32 sift_scope_write_months_ex(StringInfo blk, const SiftScopeMonthTable *months, uint32 all_off, uint32 all_len, struct SiftOptWriters *opt, uint32 top2_min_rows);
extern void sift_scope_write_flat(void *arg, const void *bytes, uint64 n);
extern void sift_scope_stream_range(SiftScopeWrite *out, const SiftScopeSection *section, uint64 off, uint64 len);

/* The canonical dictionary of a build: text -> code, in the order of first use */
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
extern void sift_scope_excl_merge_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeShape shape, SiftKeyExcl **dstp);
extern void sift_join_merge_l2_sources(const SiftScopeBuildSpec *spec, const SiftJoinSrc *src, uint32 nsrc,
									   SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
									   SiftScopeDayTable *days, SiftKeyExcl **excl);

/* ent_month.c */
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
/* nrows: the rows of a full build, whose summary keeps at most nrows / SIFT_ENT_MONTH_MIN_ROWS entries; 0: a delta, kept whole */
extern SiftEntityMonthAcc *sift_em_begin(MemoryContext mcxt, SiftScopeShape shape, const double (*bin_cut)[2], Size budget, uint64 nrows);
extern void sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src);
/* Streams the summary into out; false and nothing when it has more entries than the rows of its build are worth */
extern bool sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out);
extern void sift_em_merge_sections(const SiftScopeSection *secs, uint32 nsecs, SiftScopeWrite *out);
extern uint32 sift_em_nentries(const SiftScopeSection *sec);

/* route.c & route_parts.c delta provenance */
typedef struct SiftRouteView
{
	SiftEntRouteHeader h;
	const SiftScopeSection *s;
	uint64		keys;
	uint64		fences;
	uint64		ids;
	uint64		refs;
	uint64		over;
} SiftRouteView;

extern void sift_homes_keep_part(SiftHomeSet *s, uint64 part_gen);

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

extern void sift_em_set_part(SiftEntityMonthAcc *a, uint64 part_id);
#endif							/* SIFT_COL_SCOPE_INT_H */
