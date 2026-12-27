#ifndef SIFT_COL_F2_FFI_H
#define SIFT_COL_F2_FFI_H

#include "postgres.h"
#include "utils/rel.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/f2/ffi.h"
#include "col/ffi.h"
#include "core/host.h"
#include "col/f2/key/marks.h"
#include "col/granule/granule.h"
#include "access/htup_details.h"
#include "storage/bufpage.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/ffi.h"
#include "core/granule_rows.h"
#include "col/f2/part/format.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/sink/ext.h"
#include "col/granule/filter.h"
#include "core/par/portable.h"
#include "col/f2/meta.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "col/f2/del/delvec_delta.h"
#include "core/par/ffi.h"
#include "col/f2/cube/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/ffi.h"
#include "access/genam.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/f2.h"
#include "col/f2/portable.h"
#include "col/f2/key/plan.h"
#include "agg/filter_adapt.h"
#include "col/f2/prefetch/prefetch.h"
#include "table/f2/col_delta/ffi.h"
#include "utils/palloc.h"
#include "lib/stringinfo.h"
#include "core/hash.h"
#include "storage/relfilelocator.h"
#include "agg/vk/vk.h"
#include "col/f2/part/ffi.h"
#include "utils/relcache.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "agg/unnest/ffi.h"
#include "core/runtime.h"

/* Before the build of the child: the parents the option names are given the key it joins by, and the child depends on them (the parents must be of format major 2) */
extern void sift_f2_connect_resolve(Relation heap, Relation index);

/* After the build: the journal of each parent of the child (made under the lock that holds its writers out), and the journal of this index when a child is connected to it (also in the copy REINDEX CONCURRENTLY builds: the stamps of the old index are another lineage) */
extern void sift_f2_connect_build(Relation heap, Relation index);

/* ALTER INDEX of the child: the connections follow the option */
extern void sift_f2_connect_alter(Relation heap, Relation index);

typedef struct F2RsNativeOrderColC
{
	int16_t		attno;
	int16_t		indkey;
	int16_t		indoption;
	uint16_t	flags;
	int32_t		cell_kind;
	uint8_t		col_type;
	uint8_t		lane;
	uint8_t		col_kind;
	uint8_t		sort_flags;
	bool		path_empty;
	uint8_t		pad[3];
} F2RsNativeOrderColC;

struct SiftStoreScan;
typedef void (*SiftPlanEmit) (void *, const SiftParPlan *);

typedef struct SiftPlanStream
{
	SiftPlanEmit emit;
	void	   *arg;
	MemoryContext caller;
	MemoryContext cx;
	Size		bytes, peak;
	uint32		cd_view_off;
	uint32		cdview_len;
} SiftPlanStream;

typedef void (*SiftPlanVisit) (void *, SiftPlanStream *, const SiftPartitionEntry *, const SiftPartTailView *, uint64, const SiftPartDesc *);

extern Size sift_f2_plan_window(void);
extern Size sift_f2_stream_parts(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg, SiftPlanVisit visit, void *state);
extern void sift_f2_stream_ref(SiftPlanStream *stream, const SiftParPartRef *ref);
extern Size sift_f2_par_plan_stream(IndexScanDesc scan, Size bytes, SiftPlanEmit emit, void *arg);

extern void sift_f2_store_morsel_stream(struct SiftStoreScan *s, bool (*lookup) (void *, uint64), void *arg);

/* A build writes the hash of the catalog: the hash a DDL statement of the transaction left for commit is not written over it */
extern void sift_f2_schema_hash_forget(Relation index);

/* The part the sections are of: its granules (the directory, already checked by the reader) and its columns */
typedef struct SiftAuxPart
{
	uint32		ngranules;
	uint16		ncols;
	const SiftGranuleDesc *dir;
	const SiftKeySpec *km_spec;	/* the key of the marks, of the sort order of the part; NULL: it sorts by no such key */
	const uint32 *dict_n;		/* the strings of the dictionary of the part of each column (0: none), NULL: the part has no dictionary */
	uint16		nderived;
	uint32		derived_n[2];
	bool		compact_vers;
} SiftAuxPart;

/* SEC_SCHEMA of the part: its columns, its sort order and, for a sift_table, the identity of each column (NULL for a column index) */
typedef struct SiftAuxSchema
{
	int			ncols;
	int			nsort;
	uint16		sort_cols[SIFT_KEY_ORDER_MAX];
	uint8		sort_flags[SIFT_KEY_ORDER_MAX];
	const SiftPartColIdentity *ids;
} SiftAuxSchema;

/* What is wrong with the schema of the part, NULL when nothing is: then every sort column is one of the schema and of the part, and s->ids points into sec */
extern const char *sift_aux_schema(const SiftAuxPart *p, const uint8 *sec, uint64 len, SiftAuxSchema *s);

/* What is wrong with section tag of the part, NULL when nothing is or the tag is not one checked here */
extern const char *sift_aux_check(const SiftAuxPart *p, uint16 tag, const void *sec, uint64 len);

/* What is wrong with the part having no section tag, NULL when nothing is: granules that keep row versions need SEC_VERS */
extern const char *sift_aux_check_absent(const SiftAuxPart *p, uint16 tag);

/* Whether sift_aux_check validates section tag, for its caller to read it */
extern bool sift_aux_checked(uint16 tag);

/* A validation probe candidate: the address of an index entry and the partition of the batch that holds it, whose delete resolves the address against the partition's current parts */
typedef struct SiftProbeEntry
{
	uint64		tid;			/* (blk << 16) | offnum */
	uint16		part_slot;		/* partition slot in current batch */
} SiftProbeEntry;

typedef struct SiftProbeDeadHit
{
	uint16		part_slot;
	SiftPendDelRec rec;
} SiftProbeDeadHit;

typedef void (*SiftHeapProbeDeadBatch) (void *arg, const SiftProbeDeadHit *hits, int nhits);

/*
 * The versions of a HOT chain from its root (an index entry's address) on a page the caller holds locked, first to last: a redirect is followed, and the chain ends at a version that no HOT
 * update followed or whose inserter is not the deleter of the one before (its slot was reused). off: the offset of the version last returned.
 */
typedef struct SiftHotWalk
{
	Page		page;
	OffsetNumber off;
	OffsetNumber next;
	TransactionId prior;
	int			hops;
} SiftHotWalk;

extern void sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root);
extern HeapTupleHeader sift_hot_walk_next(SiftHotWalk *w);

extern bool sift_heap_probe_ended(Relation heap, uint64 tid, TransactionId *xmin, CommandId *cmin, SiftPendDelRec *del);

/* The key the spec writes its parts in; 0 for the spec of a sift_col index */
extern uint32 sift_f2_spec_key_sig(const SiftPartSpec *spec);

/* The least generation of a part that is in the key sig: 0 when every part is, PG_UINT64_MAX when none is; 0 for sig 0 */
extern uint64 sift_f2_key_trusted_gen(Relation rel, uint32 sig);

/*
 * The column c of a granule of n rows. A string column the sink asked for as codes (codes) is given as them when its chunk is a dictionary of the granule. rows (nrows of them, ascending, nrows <
 * SIFT_POINT_ROWS_MAX) are the only rows that will be read: only their values are made, and the arrays hold nothing for the others; NULL: every row. The lengths of the arrays of a group leaf are
 * made for every row and the leaf of their elements has a value for each element of the granule, so that a reader finds the elements of a row by the lengths before it.
 */
extern ColView sift_f2_decode_view(const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows);

/* The same for a worker: every array of the view is in the arena (until the caller rewinds it), false with *err when the column cannot be decoded (col/granule/filter.h).
 * memo: the strings the filters of the worker kept (col/granule/cfilt/ffi.h), NULL for none */
extern bool sift_f2_decode_view_a(SiftArena *a, SiftErr *err, const SiftStrMemo *memo, const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows, ColView *out);

/*
 * The rows (the elements) of the leaf of a path of a document that hold a value of a JSON type it could not store, or of a numeric leaf a number its typmod does not hold: their value is the
 * payload of their exception, which the view then has (xpay)
 */
extern void sift_f2_decode_payloads(const SiftGranuleView *v, int c, ColView *cv);

/* The rows of the n of a granule that have the key of leaf c (its chunk is opened once for all of them) */
extern bool *sift_f2_decode_keyp(const SiftGranuleView *v, int c, int n);

/* The value of row r of a numeric leaf that is NULL with a tag: the number of its payload, or NaN */
extern Datum sift_f2_view_numeric_exception(const ColView *cv, int r);

struct SiftRowBuf;
extern ColView sift_f2_rowbuf_view(const struct SiftRowBuf *rb, int col);

static inline bool
sift_f2_slab_desc(const SiftPartDesc *d)
{
	return (d->ext_flags & SIFT_PART_EXT_SLAB) != 0;
}

extern bool sift_f2_slab_desc_read(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber l0_head, SiftPartDesc *d, MemoryContext mcxt);
extern const SiftPlanSnapshot *sift_f2_slab_view(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *snap, MemoryContext mcxt);

/*
 * The view a parallel scan lists its units from, in mcxt: on a primary the slabs are written out as parts first and the view lists none, so that every participant opens the parts the leader
 * listed. A flush that does not land leaves that slab in the view. A slab that writers start after the flush holds no row the snapshot of the scan sees: it was taken before, and a
 * transaction appends its rows before it commits.
 */
extern const SiftPlanSnapshot *sift_f2_parallel_view(Relation rel, SiftF2Store *store, MemoryContext mcxt);

/* The part of a slab descriptor, made in CurrentMemoryContext: the rows the view read, or the d->nrows a read again finds (an ERROR when it finds others) */
extern SiftPart *sift_f2_slab_part(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id);

/* Open any descriptor yielded by sift_f2_slab_view: slab via sift_f2_slab_part, otherwise sift_part_open_desc (which also handles remote parts). */
static inline SiftPart *
sift_f2_view_part_open(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	return sift_f2_slab_desc(d) ? sift_f2_slab_part(rel, store, d, part_id) : sift_part_open_desc(rel, d, part_id);
}

struct F2Scan;
struct PartPreds;
struct SiftPinPart;

struct SiftPinSlot
{
	SiftGranuleView view;		/* over slab: the chunks the leader read, and the dictionaries of the part */
	const struct SiftPinPart *part;
	uint32		granule;
	uint32		job;			/* the place of the granule in the list of the window */
	uint16		nrows;
	const bool *decided;		/* entry k: predicate k is decided on the granule, no row of it needs the test */
	bool		any_dead;
	uint64		dead[SIFT_DV_MASK_WORDS];
	char	   *slab;
	Size		slab_cap;
};

/* Called by the scan for every granule it would read: true when the window took it (the scan does not read it) */
extern bool sift_pin_win_take(SiftPinWin *w, Relation rel, struct F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const struct PartPreds *pp, uint32 g, const bool *decided,
							  const SiftPendDelIndex *px, Snapshot snap);

extern SiftPinWin *sift_pin_win_json(Relation rel, Snapshot snap, const int *leaves, int nleaves, const SiftColDef *defs, SiftPinPartOk part_ok, void *part_arg);
extern void sift_pin_win_drain(SiftPinWin *w, uint64 *granules, uint64 *parts, uint64 *batches);

/*
 * The predicates of the scan of a sift_table: every row the threads take of a granule passes them, as the stored chunks say. The window takes no granule when one of them cannot run on the chunks
 * as they are stored (it needs a decoded value, a function, or the heap), so that the scan reads those as it always did. Called once, before the scan offers a granule
 */
extern void sift_pin_win_table_preds(SiftPinWin *w, const SiftColSchema *schema, const SiftColPred *preds, int npreds);

/*
 * Called by the scan of a sift_table for every granule it would read, with whether the granule is for the threads (eligible: every row of it is there for the snapshot as the stored values show
 * it, no bridge, pending delete or column delta touches it): true when the window took it, which it does not for a column map, or a value of a leaf of a predicate that the chunks cannot judge.
 * host is the partition entry of the part, which replay gives back to the scan, with the pin of the window, to read the granule as it would have
 */
typedef void (*SiftPinReplay) (void *arg, const void *host, SiftF2PartPin *pin, uint32 granule);
extern bool sift_pin_win_take_table(SiftPinWin *w, Relation rel, const SiftColSchema *schema, const void *host, SiftF2PartPin *pin, uint32 g, bool eligible, SiftPinReplay replay,
									void *replay_arg);

typedef struct SiftPlanScopeMap
{
	uint16		scope_ord;
	bool		loaded;
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	uint64		meta_gen;
	uint32		schema_hash;
	SiftScopeMapMeasures maps;
	bool		has_base_bins;
	SiftScopeBaseBins base_bins;
	int			nrings;
	int			ring_cols[SIFT_SCOPE_TOPK_RINGS_CAP];
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint8		nlist_cubes;
	SiftScopeLayoutListCube list_cubes[SIFT_SCOPE_LAYOUT_LIST_CUBES];
} SiftPlanScopeMap;

typedef struct SiftPlanPreagg
{
	uint64		part_gen;
	BlockNumber header_blk;
	uint32		schema_hash;
	int			ncubes;
	uint64		cov_loaded;
	int			nphys;
	int16	   *phys;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	double		cov[SIFT_PREAGG_MAX_CUBES];
} SiftPlanPreagg;

typedef void (*SiftSparseRecordFn) (void *arg, SiftPendDelRec rec);

/*
 * Scan the heap's dirty VM set once globally; when ndirty_blocks <= SIFT_SPARSE_VACUUM_BLOCKS and at most 1/16 of the heap, and dead TIDs fit maint_mem / 4,
 * materialize sorted global dead TIDs and return true; false early when the dead TIDs of the first dirty blocks, projected over all of them, overflow that budget.
 */
extern bool sift_vac_sparse_collect(const SiftVmDirtySet *vm, IndexBulkDeleteCallback callback, void *callback_state,
									uint64 **out_tids, int *out_ntids);

/* Check column-delta remapped TIDs for part d against sorted global sparse_tids; lazily loads and returns part/dir/masks when a DV check is needed so the caller can reuse them. */
extern void sift_vac_sparse_remaps(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d,
								   const SiftCdRemapMap *rm, const uint64 *sparse_tids, int sparse_ntids,
								   SiftPart **part_p, SiftGranuleDesc **dir_p, const SiftDvMask **masks_p,
								   SiftSparseRecordFn record, void *arg);

/* Batch-probe SEC_TID_HASH in hash-bucket order under BAS_VACUUM / sift_maint_ring and verify matching TIDs per granule. */
extern void sift_vac_sparse_probe_hash(Relation rel, const SiftPart *part, const SiftPartDesc *d, const SiftGranuleDesc *dir,
									   const SiftDvMask *masks, const SiftCdRemapMap *rm, const uint64 *tids, int ntids,
									   SiftSparseRecordFn record, void *arg, uint64 *probes_done);

typedef struct SiftDaymaskHdr
{
	uint32		magic;
	uint16		version;
	uint16		col;			/* 0-based leaf index of time_cols[0] */
	uint32		ngranules;
	uint32		flags;
	uint32		payload_len;
	uint32		pad;
} SiftDaymaskHdr;

StaticAssertDecl(sizeof(SiftDaymaskHdr) == 24, "SiftDaymaskHdr must be 24 bytes");

typedef struct SiftDaymaskGran
{
	int32		base_day;		/* min_day of granule */
	uint16		span;			/* max_day - min_day */
	uint8		mode;			/* SiftDaymaskMode */
	uint8		count;			/* SPARSE: n uint16 offsets (1..32); BITSET: n uint64 words (1..64) */
	uint64		data;			/* INLINE: 64-bit mask; SPARSE/BITSET: byte offset in payload */
} SiftDaymaskGran;

StaticAssertDecl(sizeof(SiftDaymaskGran) == 16, "SiftDaymaskGran must be 16 bytes");

typedef struct SiftDaymask
{
	const SiftDaymaskGran *grans;
	const uint8 *payload;
	uint32		ngranules;
	uint32		payload_len;
	uint16		col;
	bool		is_usec;
} SiftDaymask;

typedef struct SiftDaymaskBuilder SiftDaymaskBuilder;

extern SiftDaymaskBuilder *sift_daymask_begin(uint16 col, bool is_usec);
extern void sift_daymask_add_granule(SiftDaymaskBuilder *b, const SiftColIn *col, int nrows);

extern bool sift_f2_rel_key_spec(const SiftF2Rel *f, SiftKeySpec *spec);

/* The relation as the shared functions of the index scan read it: leaves, kinds, the key and the time columns, all of the store's */
extern SiftF2Rel sift_f2_store_rel(const struct SiftF2Store *s);

/*
 * Streaming SEC_KEY_MARKS builder for a part whose rows arrive one granule at a time: returns NULL from finish when the part gets none (a NaN is among the floats, a number overflowed its scale, the
 * rows are not sorted by the key or the marks do not ascend). The section is palloc'd.
 */
typedef struct SiftF2KeyMarksStream SiftF2KeyMarksStream;

extern SiftF2KeyMarksStream *sift_f2_key_marks_begin(const SiftColIn *cols, const uint16 *sort_cols, const uint8 *sort_flags, int nsort);
extern void sift_f2_key_marks_enable_subgran(SiftF2KeyMarksStream *s, uint16 time_col);
extern void sift_f2_key_marks_cap_subgran(SiftF2KeyMarksStream *s, uint64 max_sub_bytes);
extern void sift_f2_key_marks_add_granule(SiftF2KeyMarksStream *s, const SiftColIn *gcols, int nrows);
extern void *sift_f2_key_marks_finish(SiftF2KeyMarksStream *s, int ng, uint64 *len);

/* The marks of an opened part, read once and kept with it; NULL when the part has none */
extern const SiftKeyMarks *sift_part_key_marks(Relation rel, const SiftPart *part, const SiftF2Rel *f);

/* The key ranges the predicates of a scan leave (SIFT_KEY_PLAN_FULL when the key has no byte order or no predicate is on it) */
extern void sift_f2_key_plan(const SiftF2Rel *f, const SiftColDef *cols, const SiftColPred *preds, int npreds, SiftF2KeySet *keys, SiftKeyPlan *plan);

extern void sift_f2_col_stats_granule(SiftColStatsBuilder *b, int c, const SiftColIn *col, int nrows, uint32 nnull, const SiftChunkRef *ref, const SiftDictEnc *dict);
extern void sift_f2_mstats_granule(SiftMStatsBuilder *mb, const SiftColIn *cols, int nc, int nrows);
extern void *sift_f2_col_stats_finish(SiftColStatsBuilder *b, int nc, SiftDictEnc *const *dicts, uint32 ng, uint64 *len);

/* Column-projected read ahead: prefetches only the pages of wanted chunks (want[c] for column c, plus _tid when want_tids; want == NULL delegates to sift_f2_prefetch_spans). */
extern uint64 sift_f2_prefetch_cols(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 spans[][2], int nspans, const bool *want, bool want_tids);

typedef struct SiftF2PullPrune
{
	Relation	index;
	int			npred;
	const SiftColPred *pred;
	int			nzone_tests;
	const SiftColPrune *zone_tests;
	int			nelem;
	const SiftColPred *elem;
	bool		possible;		/* false: the predicates contradict one another, no row passes them */
	const struct SiftScopeRouter *router;	/* SiftF2PullSpec.router */
	SiftCfiltPred *cf;			/* of pred: the test of each on a chunk as it is stored, where cf_ok */
	bool	   *cf_ok;
	struct SiftPredSet *psets;
	SiftF2KeySet keys;
	SiftKeyPlan plan;
	SiftF2TimeWin win;

	/* the part being read */
	const SiftPart *part;
	const SiftSecDirEntry *zs;
	const SiftGranuleDesc *dir;
	int			nspans;
	int			span;
	uint32		next;			/* the next granule to look at, inside spans[span] */
	SiftF2Spans spans;
	uint32		end;			/* the first granule beyond the requested range */
	SiftZone  **zones;			/* of pred and then elem: the zones of the granules of the leaf, NULL: the part keeps none */
	SiftZone  **zone_by_leaf;	/* of zone_tests: indexed by leaf, reusing zones[] where they overlap */
	SiftCfiltPred *part_cf;		/* of pred: cf with the part's dictionary/FSST caches */
	struct SiftSkipReader *skip;
	struct SiftSkipQuery **sq;	/* of pred: skip-index queries against the open part */
	bool	   *elem_dict_none;	/* of elem: no string of the dictionary of its leaf in the part passes it */
	const SiftVariantExcSummary *exc;
	int			nexc;
	const SiftVariantExcSummary *patch;	/* of them, the leaves of granules a column delta patches */
	int			npatch;
	const struct SiftDaymask *daymask;
	bool		dm_use;
	int64		dm_lo;
	int64		dm_hi;
} SiftF2PullPrune;

typedef struct SiftRdepDirHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nentries;
	uint32		max_slice;
	uint32		entries_off;
	uint32		key_data_off;
	uint32		post_data_off;
	uint32		total_bytes;
} SiftRdepDirHdr;

typedef struct SiftRdepEntry
{
	uint64		binding_id;
	uint64		key_hash;
	uint32		key_off;
	uint16		key_len;
	uint8		domain;
	uint8		enc;
	uint32		post_off;
	uint32		post_len;
} SiftRdepEntry;

StaticAssertDecl(sizeof(SiftRdepDirHdr) == 32, "SiftRdepDirHdr must be 32 bytes");
StaticAssertDecl(sizeof(SiftRdepEntry) == 32, "SiftRdepEntry must be 32 bytes");

typedef struct SiftRdepRec
{
	uint64		binding_id;
	uint64		key_hash;
	uint32		key_off;
	uint32		slice_id;
	uint16		key_len;
	uint8		domain;
	uint8		pad;
} SiftRdepRec;

typedef struct SiftRdepBuilder
{
	MemoryContext cx;
	SiftRdepRec *recs;
	uint32		nrecs;
	uint32		rcap;
	char	   *keys;
	uint64		keys_len;
	uint64		keys_cap;
	uint64		max_bytes;
	bool		overflow;
} SiftRdepBuilder;

#define SIFT_POINT_MAGIC		0x44544E50	/* "PNTD" */
#define SIFT_POINT_VERSION		2
#define SIFT_POINT_MAX_COLS		8
#define SIFT_POINT_MAX_COMP		4		/* columns of one key */
#define SIFT_POINT_MAX_VALUES	4096
#define SIFT_POINT_ROW_BITS		13

StaticAssertDecl(SIFT_GRANULE_ROWS <= (1 << SIFT_POINT_ROW_BITS), "a row of a granule is 13 bits");

typedef struct SiftPointHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;			/* keys */
} SiftPointHdr;

typedef struct SiftPointCol
{
	uint16		leaves[SIFT_POINT_MAX_COMP];	/* the columns of the key (the others SIFT_POINT_NO_LEAF) */
	uint8		key_kind;		/* SiftPointKeyKind */
	uint8		nleaves;		/* 1..SIFT_POINT_MAX_COMP */
	uint16		flags;			/* SIFT_PCOL_* */
	uint32		log2_buckets;
	uint32		nentries;
	uint32		off_buckets;	/* in the section: nbuckets + 1 uint32 */
	uint32		off_entries;	/* in the section: nentries uint32 */
	uint32		pad;
} SiftPointCol;

StaticAssertDecl(sizeof(SiftPointHdr) == 8, "the point directory header is 8 bytes");
StaticAssertDecl(sizeof(SiftPointCol) == 32, "a key of the point directory is 32 bytes");
StaticAssertDecl(offsetof(SiftPointCol, key_kind) == 8 && offsetof(SiftPointCol, log2_buckets) == 12 && offsetof(SiftPointCol, off_entries) == 24, "the layout of a key of the point directory");

/* The header of the section of an opened part (copied into cx), or NULL when it has none, or one of another version */
typedef struct SiftPointDir
{
	SiftSecDirEntry sec;
	SiftPointHdr hdr;
	SiftPointCol cols[SIFT_POINT_MAX_COLS];
} SiftPointDir;

/* The rows a scan for the values of one predicate has to look at: refs ascending and unique, empty when no row can hold a value */
typedef struct SiftPointCands
{
	uint32		n;
	uint32	   *ref;
	const SiftColPred *pred;	/* the predicate they are for: of a key of several columns, that of the first, and the others are tested on the rows it leaves */
	SiftColValue *vals;
	int			nvals;
	int			pred_idx;		/* and its place among the predicates of the scan */
	bool		str;			/* its column holds strings, not integers */
} SiftPointCands;

/* False when no key of the directory is one the predicates of the scan name by an equality or a short list of values on each of its columns; else the rows of the part that may satisfy it, from the pages of the section it needs */
extern bool sift_point_dir_cands(Relation rel, const SiftPart *part, const SiftPointDir *pd, const SiftColSchema *schema, const SiftColPred *preds, int npreds, MemoryContext cx, SiftPointCands *pc);

/*
 * Whether the immutable part can be read for the snapshot on the device: false with the reason for a level 0 part. *cls is how its rows are seen by the snapshot (col/f2/part/ffi.h):
 * SIFT_VIS_PER_ROW leaves the decision to its granules (sift_gpu_granule_eligible). The deleters of a part (its deletion vector, the pending deletes of its partition) are no reason to
 * refuse it: the device is handed the rows the snapshot sees deleted as a mask (col/f2/gpu/dead.h). The column deltas of its partition are decided by the plan (col/f2/gpu/plan.c), by the
 * columns the query reads.
 */
extern bool sift_gpu_part_eligible(const SiftPartDesc *d, FullTransactionId snap_xmin, SiftVisClass *cls, const char **why);

/*
 * The blob of the codec (from its magic, blen bytes) as the device reads it: when a node of it is wrapped in zstd, which the device does not unwrap, the blob with the node replaced by what it
 * holds is appended to out (empty out: the blob is read as it is). False, and why, for a node the device does not take.
 */
extern bool sift_gpu_blob_unwrap(const uint8 *blob, uint32 blen, StringInfo out, const char **why);

typedef struct SiftDropResult
{
	int32		parts_dropped;
	int64		rows_dropped;	/* the live rows of the dropped parts */
	int64		bytes_reclaimed;
	int32		parts_partial;	/* the parts that span the cutoff: kept whole */
	int32		parts_unsettled;	/* wholly expired but not droppable yet: marked, or behind a column delta that patched the time column */
} SiftDropResult;

/* The extents of the wide values the rows of a part refer to, appended to the vector: the references are in the granules that keep an exception stream */
struct SiftF2Store;
struct SiftF2PartPin;
struct SiftExtVec;
extern void sift_part_wide_extents(Relation rel, struct SiftF2Store *store, struct SiftF2PartPin *pin, struct SiftExtVec *v);

/* the elements of one array column of the granule being read (a group of the spec) */
typedef struct PullGroup
{
	bool		has_layout;
	SiftArrayLayout lay;
	uint64	   *doc_valid;
	void	   *child_data[SIFT_F2_PULL_MAX_CHILD];
	uint64	   *child_valid[SIFT_F2_PULL_MAX_CHILD];
	SiftVecType child_type[SIFT_F2_PULL_MAX_CHILD];
	SiftGranuleDict *child_dict[SIFT_F2_PULL_MAX_CHILD];
	uint32		n_elems;
	uint32		(*runs)[2];		/* the elements [runs[k][0], runs[k][1]) the rows the consumer may keep hold, ascending; the element columns decode no other */
	int			nruns;
	bool		every_elem;		/* the runs are every element of the granule */
} PullGroup;

/* How the pull reaches the granules of its host: the next one (false at the end), the columns of a slice of it and the payload of an exception of a row of it (at: the row in the granule) */
typedef struct SiftF2PullHost
{
	bool		(*advance) (SiftF2Pull *p);
	void		(*fill_slice) (SiftF2Pull *p, uint16 off, uint16 cnt);
	const char *(*payload) (SiftF2Pull *p, int i, uint32 at, uint32 *len);
	void		(*end) (SiftF2Pull *p);	/* NULL: nothing to give back */
	bool		visible;		/* the rows of live are those the snapshot sees: the consumer asks no heap about them */
} SiftF2PullHost;

typedef struct PullTable PullTable;

struct SiftF2Pull
{
	Relation	index;			/* the index, or the sift_table */
	const SiftF2PullHost *host;
	PullTable  *tbl;			/* a sift_table: its scan and the granule it gives */
	const SiftCellKind *kinds;	/* per leaf of the host */
	const bool *key_leaf;		/* per leaf: the leaf of a top-level key of a jsonb document */
	Snapshot	snap;
	SiftXidCache xc;
	const SiftPlanSnapshot *plan;
	SiftF2PullSpec spec;
	MemoryContext cx;			/* the scan */
	MemoryContext ecx;			/* the partition entry: its pending deletes and its slab */
	MemoryContext pcx;			/* the part: its header, directory and deletion vector */
	MemoryContext gcx;			/* the granule or the slab: its record, ids and decoded elements */
	uint64		gcx_gen;		/* the reset of gcx that began the granule: no two granules of any pull of the process share one */
	const SiftPendDelIndex *staged_px;

	int			ent;			/* the next partition entry */
	int			pi;				/* the next part of its list */
	bool		slab_pending;
	BlockNumber l0_head;
	const SiftPartitionEntry *e;
	const SiftPlanPartList *list;
	SiftPendDelIndex *px;

	SiftF2PartPin *pin;
	SiftPart   *part;
	const SiftPartDesc *pd;
	SiftGranuleDesc *dir;
	const SiftDv *dv;
	const SiftTidIndexEntry *tix;
	SiftColDeltaPartMap *cd;	/* what the column deltas of the part say the snapshot sees of it */
	const SiftColDeltaGranMap *gm;	/* of the granule being read: NULL when the snapshot sees no patch of it, and for a slab */
	uint32		g;				/* the granule being read */
	SiftF2PullPrune prune;
	uint32		ahead[SIFT_PF_WINDOW_GRANULES];	/* the granules of the open part read next, that the predicates leave and the sink did not answer */
	int			ahead_n;
	int			ahead_at;
	SiftPartitionEntry unit_e;	/* a pull of units: the partition and the part of the unit being read, the part kept open for the next unit of it */
	SiftPartTailView unit_tv;
	const SiftPartTailView *tv;
	uint64		manifest_ver;
	SiftPlanPartList unit_list;
	SiftPartDesc unit_pd;
	SiftPart   *unit_part;
	SiftF2PullStats stats;

	uint32		n;				/* the rows of the granule or slab being sliced, and the next slice's first */
	uint32		off;
	bool		is_slab;
	bool		slab_visible;	/* href slab already resolved against p->snap */
	SiftLazyGranule lg;
	SiftGranuleView gv;
	SiftRowBuf *rb;
	const uint64 *tids;
	uint64	   *live;
	uint64	   *poison;
	PullGroup  *grp;			/* [spec.ngroups] */
	SiftGranVecCursor *cur;		/* [spec.ncols]: the cursor of each column of the granule, opened by its first slice: the chunk is opened once for all of them */
	bool	   *cur_on;			/* [spec.ncols] */
	SiftGranVecCursor *child_cur;	/* [spec.ngroups * SIFT_F2_PULL_MAX_CHILD]: the strings of an element column live as long as its cursor */
	int			nchild_cur;

	SiftVec	   *vec;			/* [spec.ncols] */
	uint64	  **valid;			/* [spec.ncols] */
	uint64	  **nan;			/* [spec.ncols]: the NaN cells of a numeric column (SiftF2PullCol.nan) */
	int64	  **bools;			/* [spec.ncols]: a text column of a bool leaf: the booleans of the slice its `->>` texts are made of (NULL: any other column) */
	SiftVexprMaskIn *masks;		/* [spec.nmasks] */
	uint64	  **mbits;			/* [spec.nmasks] */
	SiftGranVecCursor *mcur;	/* [spec.nmasks]: the rows of the key of each mask of the granule, its chunk opened by the first slice */
	bool	   *mcur_on;
	SiftF2ElemStream *es;		/* [spec.ngroups] */
	SiftF2ExtBatch out;
	uint16		slice_off;		/* the first row of the slice in the granule or the slab */
	uint8	  **xtag;			/* [spec.ncols]: the JSON type each row of the granule holds of a leaf of a key of a document, read when a payload is asked of the column */
	int		   *chunks;			/* scratch chunk list for lazy granule loading */
};

#endif	/* SIFT_COL_F2_FFI_H */
