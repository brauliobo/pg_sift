#ifndef SIFT_F2_SCOPE_INT_H
#define SIFT_F2_SCOPE_INT_H

#include "access/tableam.h"
#include "col/f2/meta.h"
#include "col/f2/cube/list_cube.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/store/store.h"
#include "col/f2/part/ffi.h"
#include "col/scope/ffi.h"
#include "core/ffi.h"
#include "common/hashfn.h"
#include "core/store/ops.h"
#include "core/limits.h"
#include "core/bounds.h"
#include "core/damage.h"
#include "col/codec/codec.h"
#include "col/ffi.h"

#define SLOT_BATCH_MAX_GRANS 64
#define SLOT_BATCH_MAX_BYTES (128U << 10)

/* What the leaves of the relation make of one declared scope: the member, the time, and the cube of the other leaves (measures: the numbers; dimensions: the booleans) */
typedef struct SiftF2ScopeCfg
{
	int			ord;
	RelFileLocator summary;
	Relation	owner;
	const SiftScopeSpec *spec;
	struct SiftF2Mem *mem;		/* the codes of a text, varchar or uuid member, NULL for an integer member */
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
extern Bitmapset *sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_int_type(Oid type);
/* The map of the codes of the key of the scope: NULL for an integer key */
struct SiftColDeltaGranMap;
struct SiftF2PartDiff;

/* What a decode of a granule reads: the leaves of the member, the time, the dimensions, the measures (the rings the row asks for in want_extra) */
enum { SIFT_F2S_NEED_MEMBER = 1, SIFT_F2S_NEED_TIME = 2, SIFT_F2S_NEED_DIMS = 4, SIFT_F2S_NEED_MEAS = 8, SIFT_F2S_NEED_ALL = 15 };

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

/* The lead keys the rows the read adds may have (the time span, or the members of its keys, the pairs loaded first when it has parts, slabs or pending deletes to prune):
 * false with no set to prune by; *empty: none can be */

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

extern bool sift_f2s_list_value_leaf(const SiftF2Store *store, int leaf);
extern bool sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
struct SiftScopeCursor;
struct SiftBuildSharedCodecs;

/* Each bucket names measure slots, so one mask selects the requested leaves even when their dictionaries reuse codes. */
typedef struct MapDispatch
{
	SiftMeasMask bucket[2 * SIFT_SCOPE_MEAS_CAP];
} MapDispatch;

typedef struct SiftMapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} SiftMapProjection;

struct SiftPreaggPart;

/* Discovered canonical dictionary for pre-seeding SiftScopeBuild (serial & parallel) */
typedef struct SiftScopeDimPlan
{
	uint32		ndict;
	char	  **dict_str;
	uint32	   *dict_len;
	struct SiftCDict *lookup;	/* code of a string when dict_str is in code order rather than sorted */
} SiftScopeDimPlan;

struct FileSet;

/* Discover low-cardinality dims + rollups from the parts of p; updates cfg, spec and plan */
struct SiftScopeCursor;
/* Discover low-cardinality dims + rollups from Phase 1 summary (build_fused.c); false when Phase 1 cannot decide exactly */
struct SiftBuildSharedCodecs;
/* Bind cfg's dims and rollups from a stored SiftScopeMeta (used on open and refresh) */
extern void sift_f2s_dims_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);

/*
 * A spill of blocks of blk bytes, nslots of them kept decompressed: a reader of many places at once (a merge of the runs of a
 * build) wants more, smaller blocks
 */
static inline void
sift_scope_spill_init_blk(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name, uint32 blk, uint32 nslots)
{
	*s = (SiftScopeSpill) {.file = file, .mcxt = mcxt, .name = name, .blk = blk, .nslots = Min(nslots, SIFT_SCOPE_SPILL_SLOTS)};
}

static inline void
sift_scope_spill_init(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name)
{
	sift_scope_spill_init_blk(s, file, mcxt, name, sift_limit(scope_spill_blk, SIFT_SCOPE_SPILL_BLK),
							  SIFT_SCOPE_SPILL_SLOTS_DEFAULT);
}

static inline void
sift_scope_spill_position(SiftScopeSpill *s, BufFile *file, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);

	if (BufFileSeekBlock(file, blk) != 0 || (rem != 0 && BufFileSeek(file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in %s file: %m", s->name)));
}

static inline uint64
spill_file_offset(const SiftScopeSpill *s, uint64 off)
{
	return off - Min(off, s->prefix_cap);
}

static inline void
sift_scope_spill_seek(SiftScopeSpill *s, uint64 off)
{
	sift_scope_spill_position(s, s->file, spill_file_offset(s, off));
}

/* The first page stays inline. Longer streams spool the two columns in footer order. */
static inline void
sift_scope_spill_index(SiftScopeSpill *s, uint32 bytes, uint8 lz4)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_index_visits, count));
	const uint32 n = s->nblks;
	const uint64 end = s->disk_len + bytes;

	if (n == UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s has too many blocks", s->name),
							errhint("Use fewer scope keys or partitions per summary build.")));
	if (n < SIFT_SCOPE_SPILL_PAGE)
	{
		s->blk_off[n + 1] = end;
		s->blk_lz4[n] = lz4;
		s->count++;
	}
	else
	{
		if (n == SIFT_SCOPE_SPILL_PAGE)
		{
			s->offsets = BufFileCreateTemp(false);
			s->flags = BufFileCreateTemp(false);
			BufFileWrite(s->offsets, s->blk_off, sizeof(s->blk_off));
			BufFileWrite(s->flags, s->blk_lz4, sizeof(s->blk_lz4));
		}
		if (s->dir_seek)
		{
			sift_scope_spill_position(s, s->offsets, sizeof(uint64) * ((uint64) n + 1));
			sift_scope_spill_position(s, s->flags, n);
			s->dir_seek = false;
		}
		BufFileWrite(s->offsets, &end, sizeof(end));
		BufFileWrite(s->flags, &lz4, 1);
	}
	s->disk_len = end;
	s->nblks++;
}

/* On a forward scan the last offset of a page is already the first of the next. */
static inline uint32
sift_scope_spill_window(SiftScopeSpill *s, uint32 blk)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_window_visits, count));
	if (blk - s->first >= s->count)
	{
		const uint32 first = blk - blk % SIFT_SCOPE_SPILL_PAGE;
		const uint32 count = Min(SIFT_SCOPE_SPILL_PAGE, s->nblks - first);
		const uint32 keep = s->count && first == s->first + s->count;
		const bool local = s->offsets != NULL;
		const uint64 base = local ? 0 : s->disk_len;
		const uint64 flags = local ? 0 : base + ((uint64) s->nblks + 1) * sizeof(uint64);
		BufFile    *off_file = local ? s->offsets : s->file;
		BufFile    *flag_file = local ? s->flags : s->file;

		if (keep)
			s->blk_off[0] = s->blk_off[s->count];
		sift_scope_spill_position(s, off_file, base + (uint64) (first + keep) * sizeof(uint64));
		BufFileReadExact(off_file, s->blk_off + keep, (count + 1 - keep) * sizeof(uint64));
		sift_scope_spill_position(s, flag_file, flags + first);
		BufFileReadExact(flag_file, s->blk_lz4, count);
		s->dir_seek = local;
		s->first = first;
		s->count = count;
		s->refills++;
	}
	return blk - s->first;
}

/* An encoded block never exceeds its input, so the writer can reuse the consumed prefix in place. */
static inline void
spill_write(SiftScopeSpill *s, const char *src, uint32 bytes)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_write_visits, count));
	if (s->need_seek)
	{
		sift_scope_spill_seek(s, s->disk_len);
		s->need_seek = false;
	}
	if (s->owns_prefix && s->disk_len + bytes > s->prefix_cap)
	{
		BufFileWrite(s->file, s->prefix, s->disk_len);
		pfree(s->prefix);
		s->prefix = NULL;
		s->prefix_cap = 0;
		s->owns_prefix = false;
	}
	if (s->disk_len < s->prefix_cap)
	{
		const uint32 take = Min(bytes, s->prefix_cap - s->disk_len);

		memcpy(s->prefix + s->disk_len, src, take);
		src += take;
		bytes -= take;
	}
	if (bytes != 0)
		BufFileWrite(s->file, src, bytes);
}

static inline int
sift_scope_spill_codec(void)
{
	return sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
}

static inline void
sift_scope_spill_flush(SiftScopeSpill *s)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_flush_visits, count));
	MemoryContext old;
	char	   *packed = NULL;
	const char *src = s->wbuf;
	uint32		bytes = s->wlen;
	bool		lz4 = false;
	const int	codec = sift_scope_spill_codec();

	if (bytes == 0)
		return;
	old = MemoryContextSwitchTo(s->mcxt);
	if (sift_colz_available(codec))
	{
		const Size cap = sift_colz_bound(codec, s->wlen);

		packed = palloc(cap);
		/* Small (<= BLCKSZ) spill blocks skip ZSTD btlazy2 (level 9), whose binary-tree setup dominates tight-budget multi-pass merges. */
		const int	level = codec != SIFT_CC_ALG_ZSTD ? 1 : (s->wlen <= BLCKSZ ? 1 : 9);
		const Size	clen = sift_colz_compress(codec, level, src, s->wlen, packed, cap);

		if (clen > 0 && clen < bytes)
		{
			src = packed;
			bytes = (uint32) clen;
			lz4 = true;
		}
	}
	spill_write(s, src, bytes);
	if (packed != NULL)
		pfree(packed);
	sift_scope_spill_index(s, bytes, lz4);
	s->wlen = 0;
	MemoryContextSwitchTo(old);
}

static inline void
sift_scope_spill_append(SiftScopeSpill *s, const char *src, uint64 len)
{
	if (s->wbuf == NULL)
		s->wbuf = MemoryContextAlloc(s->mcxt, s->blk);
	s->raw_len += len;
	while (len > 0)
	{
		uint32 take = (uint32) Min((uint64) (s->blk - s->wlen), len);

		memcpy(s->wbuf + s->wlen, src, take);
		s->wlen += take;
		src += take;
		len -= take;
		if (s->wlen == s->blk)
		{
			sift_scope_spill_flush(s);
			CHECK_FOR_INTERRUPTS();
		}
	}
}

static inline void
spill_read_encoded(SiftScopeSpill *s, uint64 off, char *dst, Size len)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_read_encoded_visits, count));
	if (off < s->prefix_cap)
	{
		const Size take = Min(len, s->prefix_cap - off);

		memcpy(dst, s->prefix + off, take);
		dst += take;
		len -= take;
	}
	if (len != 0)
		BufFileReadExact(s->file, dst, len);
}

static inline uint32
spill_encoded_size(SiftScopeSpill *s, uint32 i, uint32 blk, uint32 raw)
{
	const uint64 span = s->blk_off[i + 1] - s->blk_off[i];
	const bool lz4 = s->blk_lz4[i] != 0;

	if (lz4 ? span == 0 || span >= raw : span != raw)
		SIFT_DAMAGE_OTHER_DATA(errmsg("%s: block %u spans %llu bytes for %u", s->name, blk, (unsigned long long) span, raw),
						errhint("Retry the scope build and check temporary storage."));
	return (uint32) span;
}

static inline void
sift_scope_spill_read_block(SiftScopeSpill *s, uint32 blk, uint32 raw, char *dst, char **compressed, Size *capacity)
{
	const uint32 i = sift_scope_spill_window(s, blk);
	const uint32 span = spill_encoded_size(s, i, blk, raw);

	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_read_block_visits, count));
	if (s->blk_lz4[i])
	{
		if (span > *capacity)
		{
			*compressed = *compressed == NULL ? palloc((Size) span) : repalloc(*compressed, (Size) span);
			*capacity = (Size) span;
		}
		spill_read_encoded(s, s->blk_off[i], *compressed, (Size) span);
		SIFT_INVARIANT(sift_colz_decompress(sift_scope_spill_codec(), *compressed, (Size) span, dst, raw),
					   "%s: damaged compressed spill block", s->name);
	}
	else
		spill_read_encoded(s, s->blk_off[i], dst, raw);
}

static inline const char *
sift_scope_spill_fetch(SiftScopeSpill *s, uint32 blk, uint32 raw)
{
	uint32 victim = 0;
	uint32 nslots = Min(s->nblks, s->nslots);
	char *compressed = NULL;
	Size capacity = 0;

	for (uint32 i = 0; i < nslots; i++)
	{
		if (s->rlru[i] != 0 && s->rblk[i] == blk)
		{
			s->rlru[i] = ++s->lru_clock;
			return s->rbuf[i];
		}
		if (s->rlru[i] == 0 || (s->rlru[victim] != 0 && s->rlru[i] < s->rlru[victim]))
			victim = i;
	}
	if (s->rbuf[victim] == NULL)
		s->rbuf[victim] = MemoryContextAlloc(s->mcxt, s->blk);

	const uint32 i = sift_scope_spill_window(s, blk);

	sift_scope_spill_seek(s, s->blk_off[i]);
	s->need_seek = true;
	sift_scope_spill_read_block(s, blk, raw, s->rbuf[victim], &compressed, &capacity);
	if (compressed != NULL)
		pfree(compressed);
	s->rblk[victim] = blk;
	s->rlru[victim] = ++s->lru_clock;
	s->blks_decompressed++;
	s->bytes_decompressed += raw;
	return s->rbuf[victim];
}

static inline void
sift_scope_spill_read(SiftScopeSpill *s, uint64 off, uint64 len, char *dst)
{
	while (len > 0)
	{
		uint32 blk = (uint32) (off / s->blk);
		uint32 boff = (uint32) (off % s->blk);
		uint32 raw = (uint32) Min((uint64) s->blk, s->raw_len - (uint64) blk * s->blk);
		uint32 take = (uint32) Min((uint64) (raw - boff), len);
		const char *block = blk == s->nblks ? s->wbuf : sift_scope_spill_fetch(s, blk, raw);

		memcpy(dst, block + boff, take);
		off += take;
		dst += take;
		len -= take;
	}
}

/* Writes the last block and keeps no write buffer: the spill takes no more bytes and is only read from now on */
static inline void
sift_scope_spill_seal(SiftScopeSpill *s)
{
	sift_scope_spill_flush(s);
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	s->wbuf = NULL;
}

static inline void
sift_scope_spill_free(SiftScopeSpill *s)
{
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	if (s->owns_prefix)
		pfree(s->prefix);
	sift_buffile_close(&s->offsets);
	sift_buffile_close(&s->flags);
	for (uint32 i = 0; i < SIFT_SCOPE_SPILL_SLOTS; i++)
		if (s->rbuf[i] != NULL)
			pfree(s->rbuf[i]);
	*s = (SiftScopeSpill) {0};
}

#endif	/* SIFT_F2_SCOPE_INT_H */
