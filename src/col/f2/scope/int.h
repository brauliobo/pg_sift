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

extern const SiftScopeMeasureOption *sift_f2s_measure_option(const SiftF2ScopeCfg *cfg, int leaf);
extern void sift_scope_validate_dims(const char *value);
extern void sift_scope_validate_measures(const char *value);
extern void sift_scope_validate_ring_cols(const char *value);
extern bool sift_f2s_cfg_options(Relation base, const SiftF2Store *store, int ord, const SiftScopeOptions *options, SiftF2ScopeCfg *cfg, bool missing_ok);

typedef struct SiftF2LeafShape
{
	uint64		nrows;
	uint64		nnull;
	uint64		nzones;
	uint64		nrise;
} SiftF2LeafShape;

/* Is the leaf one the summary of the scope may be made of: every leaf of an index, the ones cols(..) names of a table (the ones a column delta never patches, f2_col_delta_io.c) */
extern void sift_f2s_storage_cfg(const SiftScopeStorage *storage, const SiftF2Store *store, int ord, SiftF2ScopeCfg *cfg);
extern bool sift_f2s_delta_only(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan);
extern Bitmapset *sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_int_type(Oid type);
/* km: the map of the codes of the scope key (NULL: an integer key), the statement's own for a read; intern: km is a writer's (the build, the refresh), which gives the keys the store lacks a code */
extern SiftScopePairMap *sift_f2s_build_pairs(Relation heap, Relation rel, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km);
extern SiftScopePairMap *sift_f2s_merge_pairs(SiftScopePairMap *base, const SiftScopePairMap *edits, const SiftConnKeys *changed, bool multiset);
/* The map of the codes of the key of the scope: NULL for an integer key */
struct SiftColDeltaGranMap;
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

extern SiftF2ScopeParts *sift_f2s_refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap,
												SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const struct SiftF2PartDiff *diff);

/* Does every part read as the cubes need: each leaf of the cubes in a chunk of its own form (leaf_direct), and no value the column could not hold; of an index always */
extern const SiftGranuleDesc *sift_f2s_slot_gdesc(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g);

extern SiftF2ScopeSlot *sift_f2s_slot_of(SiftF2ScopeParts *p, uint32 gidx, uint32 *g);
/* The part's exceptions of leaves (SEC_VARIANT_EXC), read once; NULL: none */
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
extern char *sift_f2s_slot_granule_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const bool *want, SiftGranuleDesc *gd);
/* What a decode of a granule reads: the leaves of the member, the time, the dimensions, the measures (the rings the row asks for in want_extra) */
enum { SIFT_F2S_NEED_MEMBER = 1, SIFT_F2S_NEED_TIME = 2, SIFT_F2S_NEED_DIMS = 4, SIFT_F2S_NEED_MEAS = 8, SIFT_F2S_NEED_ALL = 15 };
/* The rows of granule g, or only the ascending rows at[0..nat) when at is given; member_only: their members and nothing else */
extern void sift_f2s_parts_meta(SiftF2ScopeParts *p, const SiftScopeMeta *meta);
extern void sift_f2s_patch_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftMeasMask meas_mask, SiftScopeRows *r);
/* rows (ascending, n of them) less the deleted rows the summary no longer counts: those are not in its cubes to be taken out */
extern uint32 sift_f2s_without_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n);
/* The deleted rows of the selection (at[0..n), all rows when NULL) that the summary leaves out belong to no cube */
extern void sift_f2s_exclude_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftScopeRows *r);

/* The pending deletes of the partition of the slot that the snapshot sees (built on the first ask), NULL: none */
/* What the column delta chain says of granule g of the slot for the snapshot, NULL: none (f2_scope_slot.c) */
extern bool sift_f2s_gran_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const struct SiftColDeltaGranMap *gm);
/* The member belongs to the scope key under the pairs of the read */
extern uint32 *sift_f2s_key_runs(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 key, uint32 *n);
/* The registered snapshot a refresh, or the check that one is due, counts the rows of the parts by: a parallel operation (the index cleanup of a parallel VACUUM) takes no new one, it shares the statement's of its leader */
extern Snapshot sift_f2s_fresh_snapshot(void);

/* Can this transaction not count the rows from the summary (a change of the relation that is not written, or SSI) */
extern SiftScopeReadiness sift_f2s_readiness(Relation rel, Snapshot snap);
extern SiftScopeReadiness sift_f2s_derived_readiness(Relation base, Relation summary, Snapshot snap);
extern SiftScopeReadiness sift_f2_track_readiness(Relation index, Relation heap, Snapshot snap);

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

extern void sift_f2s_rowset_member_sink(const struct SiftF2ScopeRowSet *a, int64 member, SiftScopeSpan span, SiftF2sSink *k);
/* The rows the snapshot does not see that the key owns in span, into k: SIFT_GONE_ABORT when they are too many to read */
extern uint64 sift_f2s_overlay_rows(uint64 object_rows);
/* The rows the summary covers, each physical granule once */
extern uint64 sift_f2s_parts_rows(SiftF2ScopeParts *p);

/* over_delta.c: MVCC-safe per-L0-slab, per-dirty-part DV, and rebuilt live-cube mini-delta caching */
/* An entry of the snapshot of p can be kept for later reads: they match it by its SiftSnapVisKey, which keeps the subxids a standby snapshot lists, or by xids before its xmin */
extern void sift_f2s_project_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2ScopeCfg *sc, SiftScopeNeedMask mask,
					  uint32 need, uint8 want_extra, int excl_phys, bool *want);
extern bool sift_f2s_replacements(SiftF2ScopeParts *p, uint64 cap, uint64 eligible);
extern void sift_f2s_added_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const struct SiftRowBuf *rb,
								const SiftPendDelIndex *px, uint32 buf, uint32 g, const uint16 *rows, uint32 n);
/* The lead keys the rows the read adds may have (the time span, or the members of its keys, the pairs loaded first when it has parts, slabs or pending deletes to prune):
 * false with no set to prune by; *empty: none can be */
struct SiftSlabCacheKey;
struct SiftDvDeltaEntry;

struct SiftScopeRefreshBudget;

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

extern void sift_scope_route_members_keys(const SiftScopeMeta *m, const int64 *members, uint32 nmembers,
										  int64 **keys, uint32 *nkeys, SiftScopeMultiKeyList *multi,
										  int64 **keyless, uint32 *nkeyless);
extern void sift_scope_member_mask_multi(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys,
										 const SiftScopeMultiKeyList *multi, SiftScopeReadMask *mask);

#endif							/* SIFT_F2_SCOPE_INT_H */
