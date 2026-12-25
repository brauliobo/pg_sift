/*
 * col/f2/scope/int.h - what the files of f2_scope share: the shape of the cubes the leaves of a relation make, and the entity parts as the source of a build and the entity side of a read.
 * The relation is a sift_col index or a sift_table; the store of either (col/f2/store/store.h) has the leaves, the schema and the key, and a table's the declared scopes.
 */
#ifndef SIFT_F2_SCOPE_INT_H
#define SIFT_F2_SCOPE_INT_H

#include "access/tableam.h"

#include "col/f2/cache.h"
#include "col/f2/cube/mask.h"
#include "col/f2/cube/span.h"
#include "col/f2/del/delvec.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/xstats.h"
#include "col/f2/store/store.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/cache_slot.h"
#include "core/meta_peek.h"

#define SLOT_BATCH_MAX_GRANS 64
#define SLOT_BATCH_MAX_BYTES (128U << 10)

typedef struct SiftScopeMeasureOption
{
	int			leaf;
	bool		has_bins;
	double		cut[2];
} SiftScopeMeasureOption;

/* What the leaves of the relation make of one declared scope: the member, the time, and the cube of the other leaves (measures: the numbers; dimensions: the booleans) */
typedef struct SiftF2ScopeCfg
{
	int			ord;
	RelFileLocator summary;
	Relation	owner;
	const SiftScopeSpec *spec;
	struct SiftF2Mem *mem;		/* the codes of a text, varchar or uuid member (f2_scope_mem.h), NULL for an integer member */
	int			member_leaf;
	int			time_leaf;
	int64		time_unit;
	int			topk;
	List	   *dims;
	List	   *measure_options;
	const SiftPreaggDecl *buckets;
	List	   *predicate;
	bool		explicit_dims;
	bool		explicit_measures;
	bool		explicit_rings;
	bool		store_l0;
	SiftScopeShape shape;
	int			nrings;			/* the rings of the summary: 0 without a time leaf, 1 the time leaf, up to SIFT_SCOPE_TOPK_RINGS_CAP with the order leaves below */
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			meas_leaf[SIFT_SCOPE_MEAS_CAP];
	SiftMeasMask path_meas;
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeListMeasures *list_meas;
	SiftMeasMask list_slot_mask;
	int			dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	int			dim_leaf[SIFT_SCOPE_DIMS_CAP];
	SiftScopeDimDesc dim_desc[SIFT_SCOPE_DIMS_CAP];
	bool		report_progress;
	const struct SiftF2ScopeRun *run;	/* how an index build runs the build of the summary (NULL: alone, as a refresh does) */
} SiftF2ScopeCfg;

/* An index build: the workers the summary may take, with the locks of a concurrent build, and whether PostgreSQL's sort of the addresses holds the memory of the build at the same time */
typedef struct SiftF2ScopeRun
{
	int			workers;
	bool		concurrent;
	bool		sort_resident;
	bool		maintenance;
} SiftF2ScopeRun;

/* The shape of the cubes of a build and the cuts its rows are binned around */
static inline void
sift_f2s_spec_shape(SiftScopeBuildSpec *spec, const SiftF2ScopeCfg *cfg)
{
	spec->shape = cfg->shape;
	spec->shape.dim_bins = sift_mm_any(cfg->shape.bin_meas) && (cfg->shape.ndims > 0 || cfg->shape.nrollups > 0);
	memcpy(spec->bin_cut, cfg->bin_cut, sizeof(spec->bin_cut));
}

static inline int
sift_f2s_base_measures(const SiftF2ScopeCfg *cfg)
{
	return cfg->shape.nmeas -
		(cfg->map_meas == NULL ? 0 : cfg->map_meas->n) -
		(int) sift_scope_list_meas_slots(cfg->list_meas);
}

/* The granules of the entity parts: where each part's granules sit in the global numbering of a summary, and what is read of them */
typedef struct SiftF2ScopeSlot
{
	uint64		part_gen;
	uint64		part_id;
	SiftPartDesc d;
	uint32		base;
	uint32		ng;
	uint32		phys_first;
	SiftPart   *part;
	struct SiftF2ColMap *map;	/* a sift_table: the chunks of the part as the leaves of the store have them, NULL when the part has the schema of the store */
	bool		map_read;
	SiftGranuleDesc *gdir;
	SiftZone  **zones;
	SiftZone   *excl_zones;
	bool		excl_all_null;
	bool		dirty;
	SiftDv	   *dv;
	uint32		dv_stream_len;
	bool		dv_read;
	bool		dv_stamp_read;
	SiftChainStamp dv_stamp;
	const SiftPendDelIndex *bridge_dead;
	const SiftPendDelIndex *px;	/* the pending deletes of its partition that the snapshot sees, NULL: none */
	SiftTidIndexEntry *tix;
	uint32	   *px_gran;		/* the granules that hold an address of px, ascending (sift_f2s_tid_granules); NULL: each granule may hold one */
	uint32		px_ngran;
	bool		px_gran_built;
	bool		unseen;			/* a row of it may be one the snapshot does not see: its partition has pending deletes, or its inserters are not settled */
	bool		px_lazy;		/* its partition has pending deletes that px does not hold yet: the first read of the rows of a granule builds it (sift_f2s_slot_px) */
	int			partition;
	bool		pruned;
	uint64	   *replaced;
	uint32		nreplaced;
	SiftMeasMask map_code_known;
	int32		map_code[SIFT_SCOPE_MEAS_CAP];
	struct MapDispatch *map_codes;
	bool		exc_read;
	uint32		nexc;
	const struct SiftVariantExcSummary *exc;	/* the leaves the part keeps exceptions of (SEC_VARIANT_EXC), read once */
	const struct SiftPreaggPart *preagg;
	bool		preagg_read;
	struct SiftScopeCursor *scan;
	MemoryContext window;
	uint32		first;
	uint32		count;
	uint32		end;
} SiftF2ScopeSlot;

/* part_gen -> a small integer (the slot of the part, its index in a manifest, ...): open-addressed, load at most one half; a gen of 0 is no key */
typedef struct SiftGenMap
{
	uint64	   *gen;
	uint32	   *val;
	uint32		mask;
} SiftGenMap;

/* The rows a refresh reads of a granule: those its summary counts, those the summary it replaces counts, or those it takes out of them now */
typedef enum SiftF2sView
{
	SIFT_F2S_VIEW_NEW = 0,
	SIFT_F2S_VIEW_OLD,
	SIFT_F2S_VIEW_TAKEN
} SiftF2sView;

/* The source arg of a view: the parts read in it */
typedef struct SiftF2sViewArg
{
	struct SiftF2ScopeParts *p;
	SiftF2sView view;
} SiftF2sViewArg;

/* The rows of a granule (of the slot of an entity part) that leave the cubes, kept for the 16 granules asked for last */
typedef struct SiftF2ScopeExcl
{
	int			slot;			/* -1: none */
	uint32		g;
	bool		for_summary;
	SiftF2sView view;
	uint32		n;
	uint16	   *rows;
} SiftF2ScopeExcl;

#define SIFT_F2S_EXCL_SLOTS 16

typedef struct SiftF2ScopeSpanMask
{
	SiftScopeSpan span;
	SiftScopeReadMask mask;		/* want NULL: not read */
} SiftF2ScopeSpanMask;

typedef struct SiftF2ScopeParts
{
	struct SiftScopePredicate *predicate;
	Relation	rel;
	SiftF2Store *store;
	const SiftF2ScopeCfg *sc;
	SiftF2ScopeSlot	   *s;
	int			n;
	int			nadd;			/* the parts the summary does not name, after the n it does (f2_scope_over.c) */
	int			cap;
	bool		any_dirty;
	bool		bridged;
	uint32		bridge_rows;
	MemoryContext gcx;
	MemoryContext xcx;
	MemoryContext scx;		/* the strides of the granule asked for last: the caller reads them while it decodes the rows of others, which reset gcx */
	MemoryContext dcx;		/* the dead rows of the granules asked for, kept for the keys that follow */
	SiftScopeRows **dead_rows;
	MemoryContext dcx2;		/* the member and time of the granule the stride scans decoded last: the strides of a granule are scanned one after the other */
	SiftScopeRows dec_rows;
	int			dec_slot;
	uint32		dec_g;
	SiftGenMap	gen_map;		/* part_gen -> slot of the first gen_map_n slots */
	int			gen_map_n;
	Snapshot	snap;
	Relation	heap;
	SiftKeyMap *km;				/* the map of the codes of the scope key the statement reads by, NULL for an integer key */
	SiftScopePairMap *pm;
	SiftScopePairMap *pm_object;
	const int64 *pair_unknown;
	uint32		npair_unknown;
	const int64 *pair_changed;
	uint32		npair_changed;
	const SiftScopeMeta *meta;		/* the summary of a live read: its stamps say which pairs the object was built from */
	const struct SiftScopeAbsorbed *absorbed;	/* the deleted rows the summary read or written leaves out, NULL: none */
	const struct SiftScopeAbsorbed *absorbed_old;	/* a refresh: those the summary it replaces leaves out */
	SiftF2sView view;
	SiftF2sViewArg views[SIFT_F2S_VIEW_TAKEN + 1];	/* the source args sift_f2s_view_source hands out */
	const struct SiftScopeDimPlan *dim_plan;	/* build-time canonical dictionary for SIFT_SDIM_DICT / ARR_FLAGS */
	const int64 *fkeys;			/* the keys the read asks for (ascending, distinct; none: every key): a row of the overlay whose member owns none of them is not kept, unless the rows are kept for other statements */
	uint32		nfkeys;
	const int64 *changed;		/* the members whose pairs changed since the summary for the keys of the read, ascending (the edits pm holds) */
	uint32		nchanged;
	SiftScopeDirty *key_edits;
	uint32		nkey_edits;
	uint64		membership_epoch;
	uint64		pair_gen;		/* the generation of the object whose pairs are the current ones: the map is the backend's (f2_scope_pairs.c); 0: read it from the pair relation */
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	bool		cube_live;
	MemoryContext last_cx;
	uint32		last_gidx;
	bool		has_last_gidx;
	SiftF2sView last_view;
	SiftScopeRows last_rows;
	MemoryContext mem_cx;
	uint32		mem_gidx;
	bool		has_mem_gidx;
	uint32		mem_n;
	const int64 *mem_vals;
	const uint8 *mem_nulls;
	MemoryContext batch_cx;
	int			batch_slot;
	uint32		batch_g0;
	uint32		batch_g1;
	char	   *batch_headers;
	struct SiftMemTracker *batch_mem;
	const SiftScopeBuild *build;
	bool		meta_dual_excl;
	bool		meta_excl_covered;
	bool		need_summary_excl;
	SiftMeasMask path_meas;
	SiftMeasMask map_meas;
	struct MapDispatch *map_strings;
	struct SiftF2ScopeSiblingPreagg *sibling_preagg;
	SiftMeasMask list_meas;
	bool		need_complete_maps;
	SiftScopeNeedMask need;
	SiftScopeSpan added_span;
	SiftF2ScopeSpanMask keys_mask[2];	/* the read masks of the keys and the changed members, by span (sift_f2s_keys_mask) */
	uint32		keys_mask_next;
	int			excl_leaf;		/* a query for the rows whose leaf is NULL: the leaf whose non-NULL rows leave the cubes; -1 for none */
	SiftF2ScopeExcl xcache[SIFT_F2S_EXCL_SLOTS];
	uint16	   *xscratch;		/* the dead and the non-NULL rows of a granule while the rows that leave are made: 3 * SIFT_GRANULE_ROWS */
	SiftXidCache xc;
	struct SiftF2ScopeRowSet *added;	/* the rows of the parts and slabs the summary does not hold, as the snapshot sees them (f2_scope_over.c) */
	struct SiftF2ScopeRowSet *gone;		/* the rows of the parts it holds that the snapshot does not see, read when the first key asks for them */
	MemoryContext gone_cx;				/* holds gone: a wider span reads it again */
	SiftScopeSpan gone_span;			/* the span the next read of gone is for */
	SiftScopeSpan gone_loaded;			/* the span gone was read for, once gone_read */
	bool		gone_many;				/* they are more than a read is worth */
	MemoryContext cd_cx;
	SiftF2ScopeSlot *cd_slot;
	struct SiftColDeltaPartMap *cd;
	bool		live_overlay;
	bool		skipped_missing;
	bool	   *read_slab;
	bool		has_replacements;
	bool	   *patched_leaves;
	struct SiftScopeAbsorbed *moved;	/* the rows whose column deltas a refresh counts anew: the taken view reads them too */
	const SiftPartTailView *tails;
	SiftManifestRead mr;				/* the partitions the slots belong to, as the statement read them */
	SiftGenMap	part_id_map;			/* part_id + 1 -> index in mr.entries / tails */
	const SiftPendDelIndex **px_part;	/* the pending deletes of each partition of mr that the snapshot sees, built when first asked for (sift_f2s_slot_px) */
	bool	   *px_built;
	bool		gone_read;
	bool		live_sig_ready;
	uint64		live_dv_sig;
	bool		live_all_settled;
	FullTransactionId live_settled_after;
	bool		lazy_v3;
	const SiftScopeMeta *lazy_old;
	bool	   *lazy_loaded;
	int		   *slot_order;
	uint64		lazy_extra_rows;
} SiftF2ScopeParts;

#define SIFT_F2S_SRC_PART 0x80000000U
#define SIFT_F2S_SRC_CACHED_SLAB 0x40000000U

typedef struct SiftF2CachedSlabRef
{
	uint64		part_id;
	BlockNumber slab_blk;
	bool		is_href;
} SiftF2CachedSlabRef;

struct SiftF2ScopeRowSet
{
	uint32		n;
	uint32		cap;
	int64	   *member;
	int64	   *time;
	uint8	   *time_null;
	bool		want_rings;
	int64	   *ring[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint8	   *ring_null[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint64	   *tid;
	int64	   *dim[SIFT_SCOPE_DIMS_CAP];
	int64	   *meas[SIFT_SCOPE_MEAS_CAP];
	uint8	   *meas_null[SIFT_SCOPE_MEAS_CAP];
	SiftScopeRows rows;
	uint32		nruns;
	uint32	   *run_first;		/* the rows are ordered by member: run j is rows run_first[j] .. run_first[j + 1] - 1, those of one member */
	uint32		nkeys;			/* the keys of the pairs of the object that the runs hold, ascending (key_val), each with the runs of the members that hold it: key_run[key_off[k] .. key_off[k + 1] - 1] */
	int64	   *key_val;
	uint32	   *key_off;
	uint32	   *key_run;
	SiftScopeShape shape;		/* the rows are kept for other statements: nothing here points into the one that read them */
	const SiftF2ScopeCfg *sc;
	SiftScopeNeedMask need;
	uint32	   *src;			/* where the cells of the row are: SIFT_F2S_SRC_PART | slot, SIFT_F2S_SRC_CACHED_SLAB | cslab idx, else index in bufs */
	uint32	   *g;
	uint32	   *row;
	struct SiftRowBuf **bufs;	/* the slabs the rows were read from, kept for the cells of the rows (the context of the rows) */
	uint32		nbufs;
	SiftF2CachedSlabRef *cslabs;
	uint32		ncslabs;
	int			cur_slot;		/* while the rows of a granule are added: its slot and its index in the part */
	uint32		cur_g;
	SiftF2ScopeParts *only_keys;	/* a statement's own rows: only those whose member owns one of the keys it asks for (p->fkeys) are kept */
};

static inline bool
sift_f2s_is_table(const SiftF2Store *store)
{
	return store->host->host_kind == SIFT_F2_HOST_TABLE;
}

/* Format 2.1: keep L1 node cubes measure-only when the scope carries dims, rollups, or dsets */
static inline bool
sift_f2s_use_l1_meas_only(Relation rel, const SiftScopeShape *shape)
{
	return sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_1 &&
		(shape->ndims > 0 || shape->nrollups > 0 || shape->ndsets > 0);
}

extern const SiftScopeMeasureOption *sift_f2s_measure_option(const SiftF2ScopeCfg *cfg, int leaf);
extern bool sift_f2s_map_selected(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf);
extern const double *sift_f2s_measure_cuts(const SiftF2ScopeCfg *cfg, int leaf);
extern bool sift_f2s_key_order_leaf(const SiftF2Store *store, int leaf);
extern int sift_f2s_fact_leaf(Relation base, const SiftF2Store *store, AttrNumber att);
extern void sift_scope_validate_dims(const char *value);
extern void sift_scope_validate_measures(const char *value);
extern void sift_scope_validate_ring_cols(const char *value);
extern bool sift_f2s_cfg_options(Relation base, const SiftF2Store *store, int ord, const SiftScopeOptions *options, SiftF2ScopeCfg *cfg, bool missing_ok);
extern int sift_f2s_predicate_col(Relation rel, const SiftF2Store *store, AttrNumber att);
extern struct SiftScopePredicate *sift_f2s_predicate_init(const SiftF2ScopeParts *p);
extern void sift_f2s_predicate_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *want);
extern bool sift_f2s_predicate_slab(SiftF2ScopeParts *p, const struct SiftRowBuf *rb, int row);
extern bool sift_f2s_predicate_filter(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftScopeRows *r);

extern bool sift_f2s_measure_leaf(const SiftColDef *d);
extern bool sift_f2s_plain_leaf(const SiftColDef *d);
extern int	sift_f2s_ring_kind(const SiftColDef *d);
typedef struct SiftF2LeafShape
{
	uint64		nrows;
	uint64		nnull;
	uint64		nzones;
	uint64		nrise;
} SiftF2LeafShape;

extern void sift_f2s_leaf_shape(SiftF2ScopeParts *p, int leaf, SiftF2LeafShape *sh);
/* The scopes the relation declares; supported: one path and an integer member, the ones a summary is made of (an index is refused the others when it is made, a table is not) */
extern int	sift_f2s_nscopes(const SiftF2Store *store);
extern bool sift_f2s_supported(Relation rel, const SiftF2Store *store, int ord);
/* Can the summary of a scope be built now: supported and, for a sift_table, its pairs have a plain unique btree of integer columns and a journal (nothing records them for a table, as CREATE INDEX does) */
extern bool sift_f2s_ready(Relation rel, const SiftF2Store *store, int ord);
/* Is the leaf one the summary of the scope may be made of: every leaf of an index, the ones cols(..) names of a table (the ones a column delta never patches, f2_col_delta_io.c) */
extern void sift_f2s_storage_cfg(const SiftScopeStorage *storage, const SiftF2Store *store, int ord, SiftF2ScopeCfg *cfg);
extern bool sift_f2s_delta_only(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan);
extern uint64 sift_f2s_named_rows(const SiftPlanSnapshot *plan, const SiftScopeMeta *m);
extern Bitmapset *sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern uint64 sift_f2s_read_bloom(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftF2ScopeLayout *layout);
extern Bitmapset *sift_f2s_route_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool with_time);
extern bool sift_f2s_kept(const SiftF2Store *store, const SiftScopeSpec *sp, int leaf);
extern void sift_f2s_cfg(Relation rel, const SiftF2Store *store, int ord, SiftF2ScopeCfg *sc);
extern void sift_f2s_cfg_rings_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *m);
extern bool sift_f2s_base_bins_match(const SiftF2ScopeCfg *base, const SiftScopeMeta *meta);
extern bool sift_f2s_int_type(Oid type);
/* An array of n of width bytes that follows the scope pairs (a pair map, an index of the pairs of an overlay): huge, so it may pass 1 GiB */
extern void *sift_f2s_pairs_array(uint64 n, Size width);
/* km: the map of the codes of the scope key (NULL: an integer key), the statement's own for a read; intern: km is a writer's (the build, the refresh), which gives the keys the store lacks a code */
extern SiftScopePairMap *sift_f2s_build_pairs(Relation heap, Relation rel, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km);
extern SiftScopePairMap *sift_f2s_changed_pairs(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap, SiftConnKeys *changed, bool allow_write, const char **fallback_out);
extern SiftScopePairMap *sift_f2s_changed_pairs_open(Relation owner, Relation heap, int ord, const SiftScopeMeta *old, Snapshot snap, SiftConnKeys *changed, bool allow_write, const char **fallback_out);
extern SiftScopePairMap *sift_f2s_merge_pairs(SiftScopePairMap *base, const SiftScopePairMap *edits, const SiftConnKeys *changed, bool multiset);
extern SiftScopePairMap *sift_f2s_probe_edited(SiftF2ScopeParts *p);
extern SiftScopePairMap *sift_f2s_probe_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys);
/* The members are pinned to the current context until sift_pin_cache_unpin(*pin) */
extern bool sift_f2s_probe_cache_get(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 **vals, uint32 *n, SiftCachePin **pin);
extern void sift_f2s_probe_cache_put(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 *vals, uint32 n);
extern SiftScopePairMap *sift_f2s_load_pairs(Relation heap, Relation rel, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, bool intern);
/* The map of the codes of the key of the scope: NULL for an integer key */
extern SiftKeyMap *sift_f2s_key_map(Relation heap, Relation index, const SiftScopeSpec *spec, bool write);
struct SiftF2PartDiff;

typedef struct SiftV3DiffPlan
{
	bool	   *mr_dirty;
	ScopeGenerationRunV3 *runs;
	uint32		nruns;
	SiftGenMap	named;
	uint32		dirty_parts;
	uint32		skipped_parts;
	uint32		dirty_nman;
} SiftV3DiffPlan;

typedef struct SiftV3RunIndex
{
	ScopeGenerationRunV3 *runs;
	uint32		nruns;
	uint32	   *next;
	SiftGenMap	head;
} SiftV3RunIndex;

extern bool sift_f2s_v3_plan_diff(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip,
								  SiftV3DiffPlan *plan, struct SiftF2PartDiff *d);
extern void sift_f2s_v3_plan_diff_free(SiftV3DiffPlan *plan);
extern void sift_f2s_v3_runs_build(const SiftScopeMeta *old, const SiftManifestRead *mr,
								   const uint64 *force_pids, uint32 nforce_pids, bool allow_lazy,
								   SiftV3RunIndex *idx, bool **mr_dirty_out, uint64 *lazy_rows_out,
								   uint32 *loaded_parts_out, uint32 *lazy_parts_out);
extern void sift_f2s_v3_runs_free(SiftV3RunIndex *idx);
extern SiftF2ScopeSlot *sift_f2s_lazy_slot_load(SiftF2ScopeParts *p, uint32 gidx, uint32 *g);
extern void sift_f2s_v3_attach_lazy(SiftF2ScopeParts *p, const SiftScopeMeta *old, const SiftManifestRead *mr,
									bool *mr_dirty, uint64 lazy_rows, int slot_cap);
extern SiftF2ScopeParts *sift_f2s_refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap,
												SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const struct SiftF2PartDiff *diff);
extern void sift_f2s_refresh_parts_free(SiftF2ScopeParts *p);

extern SiftF2ScopeParts *sift_f2s_parts_new(Relation rel, SiftF2Store *store, Relation heap, const SiftF2ScopeCfg *sc, Snapshot snap, SiftScopePairMap *pm, int nparts);
extern SiftF2ScopeSlot *sift_f2s_parts_add(SiftF2ScopeParts *p, const SiftPartDesc *d, uint64 part_id, uint32 base, uint32 ng);
/* The parts of an entry as the commit of edit (NULL: none) leaves them: the generations it drops out, the parts it replaces and adds in; the entity parts of a manifest read are those of its entries */
extern int	sift_f2s_parts_in_manifest(const SiftManifestRead *mr);
extern void sift_f2s_parts_of_manifest(SiftF2ScopeParts *p, const SiftManifestRead *mr, uint32 flags);

static inline bool
sift_f2s_part_at_watermark(const SiftPartDesc *part, uint32 flags)
{
	return !(flags & SIFT_SMETA_L2_ONLY) || part->level >= 2;
}
/* Does every part read as the cubes need: each leaf of the cubes in a chunk of its own form (leaf_direct), and no value the column could not hold; of an index always */
extern bool sift_f2s_leaf_direct(SiftF2ScopeParts *p, int leaf);
extern bool sift_f2s_reads_leaf(const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftF2ScopeLayout *layout, int leaf);
extern bool sift_f2s_parts_exact(SiftF2ScopeParts *p);
extern uint16 sift_f2s_stored_measures(const SiftF2ScopeCfg *sc, const SiftScopeMeta *meta);
extern SiftScopeGranSource sift_f2s_source(SiftF2ScopeParts *p);
extern bool sift_f2s_part_preagg(void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx);
extern SiftScopeEntity sift_f2s_entity(SiftF2ScopeParts *p);
extern const SiftGranuleDesc *sift_f2s_slot_gdesc(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g);
extern const SiftGranuleDesc *sift_f2s_slot_gdir(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);
extern uint64 sift_f2s_named_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m);
extern SiftF2Scope *sift_f2s_scope_open(const SiftScopeStorage *storage, int ord, Snapshot snap, int excl_col, bool live, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins);
extern void sift_f2s_close_reader(SiftF2Scope *sc);

static inline int
sift_f2s_time_slot(const SiftF2ScopeParts *p, const SiftF2Rel *f)
{
	StaticAssertStmt(SIFT_MANIFEST_TIME_COLS == 2, "manifest time column count");
	if (p->sc->time_leaf < 0)
		return -1;
	if (f->spec.time_cols[0] - 1 == p->sc->time_leaf)
		return 0;
	if (f->spec.time_cols[1] - 1 == p->sc->time_leaf)
		return 1;
	return -1;
}

static inline bool
sift_f2s_dv_meta_excludes(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, const SiftScopeSpan *span)
{
	if (span->all || !(s->d.section_flags & SIFT_PART_DESC_DV_META))
		return false;
	if (s->d.dv_nrows == 0)
		return true;
	if (s->d.col_delta_blk != InvalidBlockNumber ||
		p->sc->time_leaf < 0 ||
		p->store->spec.time_cols[0] - 1 != p->sc->time_leaf)
		return false;
	return s->d.dv_time_max < s->d.dv_time_min ||
		!sift_scope_span_meets(span, sift_scope_scale_time(s->d.dv_time_min, p->sc->time_unit),
							   sift_scope_scale_time(s->d.dv_time_max, p->sc->time_unit));
}
extern void sift_f2s_read_mask(SiftF2ScopeParts *p, const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *changed, uint32 nchanged, const SiftScopeSpan *span, SiftScopeReadMask *mask);
extern SiftF2ScopeSlot *sift_f2s_slot_of(SiftF2ScopeParts *p, uint32 gidx, uint32 *g);
extern SiftF2ScopeSlot *sift_f2s_slot_of_gen(SiftF2ScopeParts *p, uint64 gen);
extern void sift_f2s_gen_map_init(SiftGenMap *gm, uint32 expected);
extern void sift_f2s_gen_map_put(SiftGenMap *gm, uint64 gen, uint32 val);
extern bool sift_f2s_gen_map_find(const SiftGenMap *gm, uint64 gen, uint32 *val);
extern void sift_f2s_plan_part_map(const SiftPlanSnapshot *plan, SiftGenMap *gm);
#ifdef SIFT_TESTING
extern int64 sift_f2s_meta_probe_steps;
#endif
/* The part's exceptions of leaves (SEC_VARIANT_EXC), read once; NULL: none */
extern const struct SiftVariantExcSummary *sift_f2s_slot_exc(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 *n);
extern bool sift_f2s_slot_leaf_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int phys);
extern SiftGranuleView sift_f2s_build_view(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftGranuleDesc *gd);
extern void sift_f2s_project(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftGranuleView *v, bool *want);
typedef struct SiftF2sGranView
{
	SiftF2ScopeParts *p;
	SiftF2ScopeSlot *s;
	uint32		g;
	SiftGranuleDesc gd;
	SiftGranuleView v;
	bool	   *want;
	bool		batch;
	bool		projected_all;
} SiftF2sGranView;
extern bool sift_f2s_em_needed(const SiftF2ScopeParts *p);
extern bool sift_f2s_member_owned(const SiftF2ScopeParts *p, int64 member);
extern bool sift_f2s_members_any_owned(const SiftF2ScopeParts *p, const int64 *member, const uint8 *member_null, uint32 n, SiftScopeRows *r);
extern void sift_f2s_view_open(SiftF2sGranView *gv, SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g,
							   bool *want, bool batch, bool member_first, int member_phys, int excl_phys);
extern void sift_f2s_view_project_member(SiftF2sGranView *gv, int member_phys);
extern void sift_f2s_view_project_all(SiftF2sGranView *gv);
extern char *sift_f2s_slot_granule_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const bool *want, SiftGranuleDesc *gd);
extern bool sift_f2s_preagg_single_day(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days);
/* What a decode of a granule reads: the leaves of the member, the time, the dimensions, the measures (the rings the row asks for in want_extra) */
enum { SIFT_F2S_NEED_MEMBER = 1, SIFT_F2S_NEED_TIME = 2, SIFT_F2S_NEED_DIMS = 4, SIFT_F2S_NEED_MEAS = 8, SIFT_F2S_NEED_ALL = 15 };
extern void sift_f2s_decode_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, uint32 need, SiftScopeRows *r);
extern bool sift_f2s_has_row(const uint16 *rows, uint32 n, uint32 row);
extern const SiftPendDelIndex *sift_f2s_slot_pending(SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, const SiftPendDelIndex *pending);
/* over_px.c: the partitions have pending deletes or the parts unsettled inserts, which only the granules a read mask keeps are asked for */
extern bool sift_f2s_pend_need_mask(const SiftF2ScopeParts *p, const SiftManifestRead *mr);
/* The read mask of the keys and the changed members of the query within span, kept with p: the summary's L1 nodes are read once per span */
extern const SiftScopeReadMask *sift_f2s_keys_mask(SiftF2ScopeParts *p, const SiftScopeSpan *span);
/* tid_memo.c: the granules of the part of s that hold one of tids[0..n) (sorted in place), ascending and distinct (*gran palloc'd); false, *gran NULL: not named, as that costs more
 * than the granules a read visits */
extern bool sift_f2s_tid_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *tids, uint32 n, uint32 **gran, uint32 *ngran);
/* over_px.c: granule g (its SEC_TID_INDEX entry tix) may hold an address of s->px */
extern bool sift_f2s_px_may_hit(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftTidIndexEntry *tix);
/* The rows of granule g whose time is in r->span: the time leaf first, the other leaves only at those rows; *dead flags those of gone */
extern void sift_f2s_span_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, const uint16 *gone, uint32 ngone, const uint8 **dead);
extern void sift_f2s_member_mask(void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep);
extern void sift_f2s_members_cubes(void *arg, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has);
extern bool sift_f2s_member_cube(void *arg, int64 member, SiftScopeSpan span, SiftScopeCubeAcc *out);
/* The chunk of the part that holds the leaf: the leaf itself in an index and in a part that has the schema of the table */
extern int sift_f2s_slot_phys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf);
extern SiftZone sift_f2s_slot_zone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf, uint32 g);
extern const SiftDvGran *sift_f2s_slot_dv(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g);
/* The cells of the rows of one granule (slot s, granule g of its part), decoded once for all of them: cells[(rows[k] - base) * nleaves + j] is leaf leaves[j] of rows[k]; strings are copied into out */
extern void sift_f2s_granule_cells(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftScopeNewest *const *rows, int nrows, const SiftScopeNewest *base, const int *leaves, int nleaves,
									SiftF2ScopeCell *cells, MemoryContext out);
/* The rows of granule g, or only the ascending rows at[0..nat) when at is given; member_only: their members and nothing else */
extern void sift_f2s_decode_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, bool member_only, SiftScopeRows *r);
extern uint32 sift_f2s_granule_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows);
extern uint32 sift_f2s_granule_gone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows);
extern void sift_f2s_parts_meta(SiftF2ScopeParts *p, const SiftScopeMeta *meta);
extern const struct SiftScopeAbsorbed *sift_f2s_view_absorbed(const SiftF2ScopeParts *p);
extern bool sift_f2s_view_counts_cells(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s);
extern const uint16 *sift_f2s_absorbed_rows(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint32 *n);
extern SiftScopeGranSource sift_f2s_view_source(SiftF2ScopeParts *p, SiftF2sView view);
extern uint32 sift_f2s_absorbed_count(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g);
extern void sift_f2s_patch_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftMeasMask meas_mask, SiftScopeRows *r);
/* rows (ascending, n of them) less the deleted rows the summary no longer counts: those are not in its cubes to be taken out */
extern uint32 sift_f2s_without_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n);
/* The deleted rows of the selection (at[0..n), all rows when NULL) that the summary leaves out belong to no cube */
extern void sift_f2s_exclude_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftScopeRows *r);

/* f2_scope_over.c: the rows a summary lacks or counts too many, for the snapshot */
extern uint32 sift_f2s_unseen_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n);
extern void sift_f2s_parts_visibility_begin(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan);
extern void sift_f2s_stored_visibility(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan);
extern bool sift_f2s_overlay_open(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m);
/* The pending deletes of the partition of the slot that the snapshot sees (built on the first ask), NULL: none */
/* What the column delta chain says of granule g of the slot for the snapshot, NULL: none (f2_scope_slot.c) */
extern const struct SiftColDeltaGranMap *sift_f2s_slot_gran_map(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g);
extern bool sift_f2s_gran_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const struct SiftColDeltaGranMap *gm);
/* The member belongs to the scope key under the pairs of the read */
extern bool sift_f2s_owns(SiftF2ScopeParts *p, int64 member, int64 key);
extern uint32 *sift_f2s_key_runs(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 key, uint32 *n);
extern bool sift_f2s_owns_any(SiftF2ScopeParts *p, int64 member, const int64 *keys, uint32 nkeys);
/* f2_scope_cur.c: the summary of scope ord as the directory names it, opened in *m (the caller closes it); false when the scope has none. Does it name the part */
extern bool sift_f2s_object(Relation rel, int ord, SiftScopeMeta *m, uint32 open_flags);
/* The summary the first pass of a concurrent build wrote (SIFT_SCOPEREF_PREBUILT), opened in *m; false when there is none */
extern bool sift_f2s_prebuilt(Relation rel, int ord, SiftScopeMeta *m);
/* gm: the part generations the summary names -> their index in its part map */
extern void sift_f2s_meta_map(const SiftScopeMeta *m, SiftGenMap *gm);
extern bool sift_f2s_pairs_unchanged(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap);
extern bool sift_f2s_pairs_unchanged_stamps(Relation rel, int ord, const SiftScopeStampImage *stamps,
											uint64 summary_gen, Snapshot snap);
extern bool sift_f2s_refresh_edits(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, uint32 cap,
								   SiftConnKeys *changed, SiftScopePairMap **edits, bool allow_write, const char **fallback_out, bool *journal_lagged);
/* Are the pairs of the summary unchanged under snap; for_refresh: the check of a maintenance step, which keeps what it found for the refresh of its transaction */
extern bool sift_f2s_pair_journals_current(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, bool for_refresh, bool *journal_lagged);
extern bool sift_derived_lock_inputs(Relation heap, Relation index, List **locks);
extern bool sift_f2s_scope_tables_lock_nowait(Relation rel, int ord, List **locks);
extern void sift_f2s_scope_tables_unlock(List *locks);
/* The registered snapshot a refresh, or the check that one is due, counts the rows of the parts by: a parallel operation (the index cleanup of a parallel VACUUM) takes no new one, it shares the statement's of its leader */
extern Snapshot sift_f2s_fresh_snapshot(void);

/* A summary of a table is of the leaves the table had when it was built: with another schema (a column added, dropped, renamed or changed in type since) it is another set of cubes and is not read */
extern bool sift_f2s_schema_matches(const SiftF2Store *store, const SiftScopeMeta *m);
/* The members whose pairs of the scope keys changed since the summary, ascending, palloc'd in *out (NULL: none); false when the journals cannot name them, or they are more than a read overlays. nkeys 0: every key, and any change is false */
extern bool sift_f2s_pair_edits(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, int64 **out, uint32 *nout);
/* Can this transaction not count the rows from the summary (a change of the relation that is not written, or SSI) */
extern SiftScopeReadiness sift_f2s_readiness(Relation rel, Snapshot snap);
extern SiftScopeReadiness sift_f2s_readiness_memo(Relation rel, Snapshot snap);
extern SiftScopeReadiness sift_f2s_derived_readiness(Relation base, Relation summary, Snapshot snap);
extern SiftScopeReadiness sift_f2_track_readiness(Relation index, Relation heap, Snapshot snap);
/* Does no column delta of a partition of the manifest patch a column the summary of the scope reads */
extern bool sift_f2s_cfg_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftF2ScopeLayout *layout, uint64 version);
extern bool sift_f2s_route_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool with_time, uint64 version);
extern bool sift_f2s_table_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_deltas_clear(Relation rel, const SiftF2Store *store, int ord, uint64 version);
extern SiftScopePairMap *sift_f2s_pairs(SiftF2ScopeParts *p);
/* The pairs of the object with those of the changed members as the snapshot sees them, for the scope keys the read asks for (f2_scope_pairs.c) */
/* The map of the object of generation object_gen that the backend kept, pinned for reader; NULL when it holds none */
extern bool sift_f2s_all_pair_edits(SiftF2ScopeParts *p, int64 **out, uint32 *nout);
/* The pairs as the snapshot sees them; kept for the object of generation object_gen when settled (no pair of any key changed since the summary: they are the object's), else in reader */
extern SiftScopePairMap *sift_f2s_object_pairs(SiftF2ScopeParts *p);
extern struct SiftF2ScopeRowSet *sift_f2s_rowset_new(SiftF2ScopeParts *p, bool owned_only);
extern void sift_f2s_rowset_room(struct SiftF2ScopeRowSet *a, uint32 extra);
extern void sift_f2s_rowset_append(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row);
extern void sift_f2s_rowset_finish(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a);
extern void sift_f2s_rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a);

/* over_days.c: where the rows of the overlay go: all into *one, or (one NULL) each into day[day of its time - d_lo], made at its first row */
typedef struct SiftF2sSink
{
	SiftScopeShape shape;
	const double (*bin_cut)[2];
	SiftScopeCubeAcc *one;
	SiftScopeCubeAcc **day;
	int32		d_lo;
	uint32		nd;
} SiftF2sSink;

extern SiftF2sSink sift_f2s_sink_one(SiftScopeCubeAcc *out, const SiftF2ScopeCfg *sc);
extern SiftF2sSink sift_f2s_sink_days(const SiftF2ScopeCfg *sc, int32 d_lo, uint32 nd);
extern void sift_f2s_sink_add(SiftF2sSink *k, const SiftScopeRows *r, uint32 i, int64 t);
extern SiftScopeCubeAcc *sift_f2s_sink_take(SiftF2sSink *k, int32 d);
extern void sift_f2s_sink_free(SiftF2sSink *k);
extern bool sift_f2s_prepare_gone(SiftF2ScopeParts *p, SiftScopeSpan span);
extern void sift_f2s_rowset_run_sink(const struct SiftF2ScopeRowSet *a, uint32 run, SiftScopeSpan span, SiftF2sSink *k);
extern void sift_f2s_rowset_member_sink(const struct SiftF2ScopeRowSet *a, int64 member, SiftScopeSpan span, SiftF2sSink *k);
extern void sift_f2s_rowset_sink(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k);
/* The rows the snapshot does not see that the key owns in span, into k: SIFT_GONE_ABORT when they are too many to read */
extern SiftScopeGone sift_f2s_gone_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k);
extern uint64 sift_f2s_overlay_rows(uint64 object_rows);
/* The rows the summary covers, each physical granule once */
extern uint64 sift_f2s_parts_rows(SiftF2ScopeParts *p);
extern uint64 sift_f2s_overlay_cap(SiftF2ScopeParts *p);
extern void sift_f2s_prime_slots(SiftF2ScopeParts *p, int first, int end, const SiftScopeReadMask *mask, bool gone);
extern bool sift_f2s_added_cube(void *arg, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out);
extern SiftScopeGone sift_f2s_gone_cube(void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out);
extern bool sift_f2s_gone_cache_has(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span);
extern bool sift_f2s_gone_cache_get(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, SiftScopeCubeAcc *out, SiftScopeGone *result);
extern void sift_f2s_gone_cache_put(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, const SiftScopeCubeAcc *cube);
extern bool sift_f2s_slot_dirty(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);
extern bool sift_f2s_slot_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);
extern uint32 sift_f2s_added_months(void *arg, int64 scope_key, const int32 **months);

/* over_delta.c: MVCC-safe per-L0-slab, per-dirty-part DV, and rebuilt live-cube mini-delta caching */
/* An entry of the snapshot of p can be kept for later reads: they match it by its SiftSnapVisKey, which keeps the subxids a standby snapshot lists, or by xids before its xmin */
extern bool sift_f2s_snap_cacheable(const SiftF2ScopeParts *p);
extern void sift_f2s_project_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2ScopeCfg *sc, SiftScopeNeedMask mask,
					  uint32 need, uint8 want_extra, int excl_phys, bool *want);
extern bool sift_f2s_rows_exact(const SiftF2ScopeParts *p, const struct SiftRowBuf *rb);
extern bool sift_f2s_replacements(SiftF2ScopeParts *p, uint64 cap, uint64 eligible);
extern void sift_f2s_added_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const struct SiftRowBuf *rb,
								const SiftPendDelIndex *px, uint32 buf, uint32 g, const uint16 *rows, uint32 n);
extern void sift_f2s_added_slab_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const struct SiftRowBuf *rb, const SiftPendDelIndex *px, uint32 buf);
extern uint8 sift_f2s_slab_meas_null(const struct SiftRowBuf *rb, int leaf, int r);
/* The lead keys the rows the read adds may have (the time span, or the members of its keys, the pairs loaded first when it has parts, slabs or pending deletes to prune):
 * false with no set to prune by; *empty: none can be */
extern bool sift_f2s_added_keyset(SiftF2ScopeParts *p, const SiftManifestRead *mr, const SiftF2Rel *f, SiftF2KeySet *ks, bool *empty);
struct SiftSlabCacheKey;
extern bool sift_f2s_added_part_cached(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, int slot, struct SiftSlabCacheKey *key);
extern void sift_f2s_cache_added_part(const struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const SiftF2ScopeSlot *s,
									const struct SiftSlabCacheKey *key, uint32 at);
extern bool sift_f2s_added_slab_cached(struct SiftF2ScopeRowSet **a, SiftF2ScopeParts *p, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftPendDelIndex *px, MemoryContext cx, uint64 *rows, uint64 max_rows);
extern void sift_f2s_cached_slab_cells(SiftF2ScopeParts *p, const SiftF2CachedSlabRef *ref, const SiftF2ScopeAdded *const *order, int count, const SiftF2ScopeAdded *base,
									   const int *leaves, int nleaves, SiftF2ScopeCell *cells, MemoryContext out);
struct SiftDvDeltaEntry;
extern SiftScopeRows sift_f2s_dv_entry_rows(const struct SiftDvDeltaEntry *e);
extern void sift_f2s_decode_dv_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftDv *dv, SiftScopeNeedMask need,
									   const struct SiftDvDeltaEntry *prefix, uint32 total, struct SiftDvDeltaEntry *out);
extern bool sift_f2s_dv_delta_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k);
extern bool sift_f2s_live_cube_lookup(SiftF2ScopeParts *p, int64 scope_key, int32 month, bool unfiltered_excl, bool distinct, SiftScopeCubeAcc *out, bool *have);
extern void sift_f2s_live_cube_store(SiftF2ScopeParts *p, int64 scope_key, int32 month, bool unfiltered_excl, bool distinct, const SiftScopeCubeAcc *cube);

/* The part of a slot, opened in the context of the parts when first asked: it outlives every context of a read */
static inline SiftPart *
sift_f2s_slot_part(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (s->part == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->part = sift_part_open_desc(p->rel, &s->d, (uint32) s->part_id);
		MemoryContextSwitchTo(old);
	}
	return s->part;
}

static inline MemoryContext
sift_f2s_cx(SiftF2ScopeParts *p, MemoryContext *slot, const char *name)
{
	if (*slot == NULL)
		*slot = sift_mem_allocset_create(GetMemoryChunkContext(p), name);
	return *slot;
}

static inline MemoryContext
sift_f2s_gcx_reset(SiftF2ScopeParts *p)
{
	MemoryContext cx = sift_f2s_cx(p, &p->gcx, "sift scope granule");

	MemoryContextReset(cx);
	return cx;
}

struct SiftScopeRefreshBudget;
extern bool sift_f2s_checkpoint_diff_pairs(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store,
										   SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old,
										   const struct SiftScopeRefreshBudget *rb, uint64 live_rows,
										   uint64 rebuild_steps, SiftConnKeys *changed,
										   SiftScopePairMap **edits_out, bool *ranged,
										   const char **fallback_reason_out);
/* The lowest members whose pairs differ between the checkpoint of a summary and the live pairs, ascending and at most limit of them (more: others differ above them), and the live pairs, all in cx */
typedef struct SiftF2sCkptDiff
{
	int64	   *members;
	uint32		n, cap, limit;
	bool		more;
	bool		have_last_diff;
	bool		resumed;
	int64		last_diff_member;
	uint64		total_changed_members;
	uint64		ckpt_members;
	uint64		ckpt_pairs;
	SiftScopePairMap *live;
	MemoryContext cx;
} SiftF2sCkptDiff;
/* Stream-diff the pair checkpoint of old against the live pairs under snap, when the journals cannot name the changes, into a new context under the current one (out->cx, which sift_f2s_checkpoint_diff_free releases); write: code new keys, as a refresh does. False (and no context) when the checkpoint is inexact */
extern bool sift_f2s_checkpoint_diff(Relation heap, Relation owner, const SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, bool write, uint32 limit, SiftF2sCkptDiff *out);
/* Close the live pairs of a checkpoint diff (the files of live pairs past their budget) and delete its context */
extern void sift_f2s_checkpoint_diff_free(SiftF2sCkptDiff *d);
/* cur.c: resume a ranged checkpoint diff past the highest member reconciled by the previous step when no pair edits intervened */
extern void sift_f2s_range_resume_record(Relation owner, int ord, uint64 gen, int64 after_member, Snapshot snap);
extern void sift_f2s_range_resume_clear(Relation owner, int ord);
extern bool sift_f2s_range_resume_start(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap, int64 *start_member_out);
/* cur.c: the checkpoint diff of the summary under snap, taken from the check of the same transaction when it parked one; false when the checkpoint is inexact */
extern bool sift_f2s_checkpoint_changes(Relation owner, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopeMeta *old, Snapshot snap, SiftF2sCkptDiff *out);
/* Do the live pairs differ from the checkpoint (or is it inexact); park: keep the diff for the refresh of the same transaction */
extern bool sift_f2s_checkpoint_changed(Relation owner, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopeMeta *old, Snapshot snap, bool park);

typedef struct SiftScopeMultiKeyList
{
	int64	   *keys;
	uint32	   *offs;
	uint32	   *cnts;
	uint32		nmulti;
	uint32		nkeys;
	uint32		cap_keys;
} SiftScopeMultiKeyList;

typedef struct SiftScopePck2Cursor
{
	const SiftScopeSection *s;
	SiftPairCkptV2Hdr h;
	bool		valid;
	uint64		bidx;
	SiftPairBlockV2 blk;
	bool		has_next_first;
	int64		next_first;
	const char *raw;
	char	   *owned;
	const char *cur_p;
	const char *cur_end;
	bool		cur_bad;
	uint16		mem_idx;
	int64		cur_mem;
	uint64		cur_nd;
	bool		peek_valid;
	bool		have_last;
	int64		last_mem;
	const char *last_val_p;
	uint64		last_nd;
	bool		have_prev_query;
	int64		prev_query_mem;
} SiftScopePck2Cursor;

extern void sift_scope_pck2_cursor_open(SiftScopePck2Cursor *c, const SiftScopeSection *s);
extern uint32 sift_scope_pck2_cursor_lookup(SiftScopePck2Cursor *c, int64 member, int64 *keys, uint32 max);
extern void sift_scope_pck2_cursor_close(SiftScopePck2Cursor *c);

extern void sift_scope_route_members_keys(const SiftScopeMeta *m, const int64 *members, uint32 nmembers,
										  int64 **keys, uint32 *nkeys, SiftScopeMultiKeyList *multi,
										  int64 **keyless, uint32 *nkeyless);
extern void sift_scope_member_mask_multi(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys,
										 const SiftScopeMultiKeyList *multi, SiftScopeReadMask *mask);

#endif							/* SIFT_F2_SCOPE_INT_H */
