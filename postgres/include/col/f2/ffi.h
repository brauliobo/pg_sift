#ifndef SIFT_COL_F2_FFI_H
#define SIFT_COL_F2_FFI_H
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_f2_agg_host[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_scan[])(void);
#include "postgres.h"
#include "utils/rel.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/f2/ffi.h"
#include "col/ffi.h"
#include "core/host.h"
#include "col/granule/granule.h"
#include "access/htup_details.h"
#include "storage/bufpage.h"
#include "col/f2/del/pend.h"
#include "col/granule/filter.h"
#include "core/sift.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/part/ffi.h"
#include "core/sift.h"
#include "col/f2/f2.h"
#include "core/scan_types.h"
#include "col/f2/cube/int.h"
#include "access/genam.h"
#include "col/f2/portable.h"
#include "agg/vec.h"
#include "agg/vk/vk.h"
#include "table/f2/ffi.h"
#include "utils/palloc.h"
#include "lib/stringinfo.h"
#include "core/cpu.h"
#include "storage/relfilelocator.h"
#include "utils/relcache.h"
#include "core/f2/meta.h"
#include "core/f2/meta.h"
#include "core/runtime.h"
extern void sift_f2_connect_resolve(Relation heap, Relation index);
extern void sift_f2_connect_build(Relation heap, Relation index);
#define sift_f2_connect_alter ((void (*)(Relation heap, Relation index)) sift_vtbl_f2_storage_host_pg[105])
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
typedef struct SiftPlanStream SiftPlanStream;
typedef void (*SiftPlanVisit) (void *, SiftPlanStream *, const SiftPartitionEntry *, const SiftPartTailView *, uint64, const SiftPartDesc *);
extern Size sift_f2_plan_window(void);
extern Size sift_f2_stream_parts(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg, SiftPlanVisit visit, void *state);
extern void sift_f2_stream_ref(SiftPlanStream *stream, const SiftParPartRef *ref);
extern Size sift_f2_par_plan_stream(IndexScanDesc scan, Size bytes, SiftPlanEmit emit, void *arg);
#define sift_f2_store_morsel_stream ((void (*)(struct SiftStoreScan *s, bool (*lookup) (void *, uint64), void *arg)) sift_vtbl_f2_storage_host_pg[169])
#define sift_f2_schema_hash_forget ((void (*)(Relation index)) sift_vtbl_f2_storage_host_pg[156])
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
typedef struct SiftAuxSchema
{
	int			ncols;
	int			nsort;
	uint16		sort_cols[SIFT_KEY_ORDER_MAX];
	uint8		sort_flags[SIFT_KEY_ORDER_MAX];
	const SiftPartColIdentity *ids;
} SiftAuxSchema;
#define sift_aux_schema ((const char *(*)(const SiftAuxPart *p, const uint8 *sec, uint64 len, SiftAuxSchema *s)) sift_vtbl_f2_agg_host[18])
#define sift_aux_check ((const char *(*)(const SiftAuxPart *p, uint16 tag, const void *sec, uint64 len)) sift_vtbl_f2_agg_host[15])
#define sift_aux_check_absent ((const char *(*)(const SiftAuxPart *p, uint16 tag)) sift_vtbl_f2_agg_host[16])
#define sift_aux_checked ((bool (*)(uint16 tag)) sift_vtbl_f2_agg_host[17])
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
#define sift_heap_probe_ended ((bool (*)(Relation heap, uint64 tid, TransactionId *xmin, CommandId *cmin, SiftPendDelRec *del)) sift_vtbl_f2_storage_host_pg[230])
extern uint32 sift_f2_spec_key_sig(const SiftPartSpec *spec);
extern uint64 sift_f2_key_trusted_gen(Relation rel, uint32 sig);
#define sift_f2_decode_view ((ColView (*)(const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows)) sift_vtbl_f2_storage_host_pg[106])
#define sift_f2_decode_view_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftStrMemo *memo, const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows, ColView *out)) sift_vtbl_f2_storage_host_pg[107])
#define sift_f2_decode_payloads ((void (*)(const SiftGranuleView *v, int c, ColView *cv)) sift_vtbl_f2_storage_storage_root[30])
#define sift_f2_decode_keyp ((bool * (*)(const SiftGranuleView *v, int c, int n)) sift_vtbl_f2_storage_storage_root[29])
extern Datum sift_f2_view_numeric_exception(const ColView *cv, int r);
struct SiftRowBuf;
extern ColView sift_f2_rowbuf_view(const struct SiftRowBuf *rb, int col);
static inline bool
sift_f2_slab_desc(const SiftPartDesc *d)
{
	return (d->ext_flags & SIFT_PART_EXT_SLAB) != 0;
}
extern bool sift_f2_slab_desc_read(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber l0_head, SiftPartDesc *d, MemoryContext mcxt);
#define sift_f2_slab_view ((const SiftPlanSnapshot * (*)(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *snap, MemoryContext mcxt)) sift_vtbl_f2_storage_storage_root_scan[12])
extern const SiftPlanSnapshot *sift_f2_parallel_view(Relation rel, SiftF2Store *store, MemoryContext mcxt);
#define sift_f2_slab_part ((SiftPart *(*)(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)) sift_vtbl_f2_storage_host_pg[158])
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
#define sift_pin_win_take ((bool (*)(SiftPinWin *w, Relation rel, struct F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const struct PartPreds *pp, uint32 g, const bool *decided, const SiftPendDelIndex *px, Snapshot snap)) sift_vtbl_f2_storage_host_pg[282])
extern SiftPinWin *sift_pin_win_json(Relation rel, Snapshot snap, const int *leaves, int nleaves, const SiftColDef *defs, SiftPinPartOk part_ok, void *part_arg);
extern void sift_pin_win_drain(SiftPinWin *w, uint64 *granules, uint64 *parts, uint64 *batches);
typedef void (*SiftPinReplay) (void *arg, const void *host, SiftF2PartPin *pin, uint32 granule);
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
typedef struct SiftPlanPreagg SiftPlanPreagg;
typedef void (*SiftSparseRecordFn) (void *arg, SiftPendDelRec rec);
extern bool sift_vac_sparse_collect(const SiftVmDirtySet *vm, IndexBulkDeleteCallback callback, void *callback_state, uint64 **out_tids, int *out_ntids);
extern void sift_vac_sparse_remaps(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d,
								   const SiftCdRemapMap *rm, const uint64 *sparse_tids, int sparse_ntids,
								   SiftPart **part_p, SiftGranuleDesc **dir_p, const SiftDvMask **masks_p,
								   SiftSparseRecordFn record, void *arg);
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
#define sift_daymask_begin ((SiftDaymaskBuilder *(*)(uint16 col, bool is_usec)) sift_vtbl_f2_storage_host[2])
extern void sift_daymask_add_granule(SiftDaymaskBuilder *b, const SiftColIn *col, int nrows);
extern bool sift_f2_rel_key_spec(const SiftF2Rel *f, SiftKeySpec *spec);
extern SiftF2Rel sift_f2_store_rel(const struct SiftF2Store *s);
typedef struct SiftF2KeyMarksStream SiftF2KeyMarksStream;
extern SiftF2KeyMarksStream *sift_f2_key_marks_begin(const SiftColIn *cols, const uint16 *sort_cols, const uint8 *sort_flags, int nsort);
extern void sift_f2_key_marks_enable_subgran(SiftF2KeyMarksStream *s, uint16 time_col);
extern void sift_f2_key_marks_cap_subgran(SiftF2KeyMarksStream *s, uint64 max_sub_bytes);
extern void sift_f2_key_marks_add_granule(SiftF2KeyMarksStream *s, const SiftColIn *gcols, int nrows);
extern void *sift_f2_key_marks_finish(SiftF2KeyMarksStream *s, int ng, uint64 *len);
extern const SiftKeyMarks *sift_part_key_marks(Relation rel, const SiftPart *part, const SiftF2Rel *f);
extern void sift_f2_key_plan(const SiftF2Rel *f, const SiftColDef *cols, const SiftColPred *preds, int npreds, SiftF2KeySet *keys, SiftKeyPlan *plan);
extern void sift_f2_col_stats_granule(SiftColStatsBuilder *b, int c, const SiftColIn *col, int nrows, uint32 nnull, const SiftChunkRef *ref, const SiftDictEnc *dict);
extern void sift_f2_mstats_granule(SiftMStatsBuilder *mb, const SiftColIn *cols, int nc, int nrows);
extern void *sift_f2_col_stats_finish(SiftColStatsBuilder *b, int nc, SiftDictEnc *const *dicts, uint32 ng, uint64 *len);
#define sift_f2_prefetch_cols ((uint64 (*)(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 spans[][2], int nspans, const bool *want, bool want_tids)) sift_vtbl_col_host_pg[27])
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
typedef struct SiftRdepBuilder SiftRdepBuilder;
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
typedef struct SiftPointDir SiftPointDir;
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
#define sift_point_dir_cands ((bool (*)(Relation rel, const SiftPart *part, const SiftPointDir *pd, const SiftColSchema *schema, const SiftColPred *preds, int npreds, MemoryContext cx, SiftPointCands *pc)) sift_vtbl_f2_storage_host_pg[295])
#define sift_gpu_part_eligible ((bool (*)(const SiftPartDesc *d, FullTransactionId snap_xmin, SiftVisClass *cls, const char **why)) sift_vtbl_col_host_pg[30])
extern bool sift_gpu_blob_unwrap(const uint8 *blob, uint32 blen, StringInfo out, const char **why);
typedef struct SiftDropResult
{
	int32		parts_dropped;
	int64		rows_dropped;	/* the live rows of the dropped parts */
	int64		bytes_reclaimed;
	int32		parts_partial;	/* the parts that span the cutoff: kept whole */
	int32		parts_unsettled;	/* wholly expired but not droppable yet: marked, or behind a column delta that patched the time column */
} SiftDropResult;
struct SiftF2Store;
struct SiftF2PartPin;
struct SiftExtVec;
#define sift_part_wide_extents ((void (*)(Relation rel, struct SiftF2Store *store, struct SiftF2PartPin *pin, struct SiftExtVec *v)) sift_vtbl_f2_storage_host_pg[271])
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
typedef struct SiftF2PullHost SiftF2PullHost;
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
#include "access/transam.h"
#include "storage/itemptr.h"
#include "access/tableam.h"
#include "nodes/execnodes.h"
#include "utils/tuplesort.h"
#include "utils/memutils.h"
#define SIFT_UNIQ_SHM_STRIPES	256
#define SIFT_UNIQ_SHM_BUCKETS	65536
#define SIFT_UNIQ_SHM_SLOTS		131072
#define SIFT_UNIQ_INLINE_MAX	16			/* the canonical bytes of a key of at most this many are kept in the entry */
typedef struct SiftShmUniqEntry
{
	RelFileLocator locator;		/* 12 B: the unique index */
	uint32		key_hash;		/* 4 B: the hash of the key by the hash functions of its types (numeric 1.0 and 1.00 hash alike) */
	uint64		key_fp64;		/* 8 B: another 64-bit hash of the same key */
	TransactionId xid;			/* 4 B: the (sub)transaction that staged the row */
	uint32		prev_slot;			/* 4 B */
	uint64		heap_tid;		/* 8 B: the heap tuple of the row, packed (block << 16 | offset) */
	uint8		inline_key[SIFT_UNIQ_INLINE_MAX];	/* 16 B: the canonical bytes of the key when inline_len says so */
	uint16		inline_len;		/* 2 B: the length of inline_key, or SIFT_UNIQ_LEN_EXTERNAL */
	uint16		state;			/* 2 B: SiftUniqSlotState */
	uint32		next_slot;		/* 4 B: the next entry of the bucket, plus one; 0 ends it */
} SiftShmUniqEntry;
StaticAssertDecl(sizeof(SiftShmUniqEntry) == 64, "an entry of the unique key registry is one cache line");
StaticAssertDecl(offsetof(SiftShmUniqEntry, heap_tid) == 32, "heap_tid of an entry is at byte 32");
StaticAssertDecl(offsetof(SiftShmUniqEntry, inline_key) == 40, "inline_key of an entry is at byte 40");
StaticAssertDecl(SIFT_UNIQ_SHM_SLOTS % SIFT_UNIQ_SHM_STRIPES == 0 && SIFT_UNIQ_SHM_BUCKETS % SIFT_UNIQ_SHM_STRIPES == 0, "every stripe has the same entries and buckets");
#define sift_f2_unique_insert ((bool (*)(Relation index, Relation heap, Datum *values, bool *isnull, ItemPointer heap_tid, IndexUniqueCheck check, IndexInfo *info)) sift_vtbl_f2_storage_host_pg[189])
typedef struct SiftF2UniqueBuild SiftF2UniqueBuild;
struct SiftF2Rel;
struct StageSliceCursor;
#define sift_f2_unique_order_matches ((bool (*)(Relation index, const struct SiftF2Rel *f)) sift_vtbl_f2_storage_host_pg[190])
typedef struct SiftUniqFilterHdr
{
	uint32		magic;
	uint16		version;
	uint8		nprobes;
	uint8		flags;
	uint32		nblocks;
	uint32		nkeys;
} SiftUniqFilterHdr;
StaticAssertDecl(sizeof(SiftUniqFilterHdr) == 16, "SiftUniqFilterHdr must be 16 bytes");
typedef struct SiftUniqFilterBuild SiftUniqFilterBuild;
#include "col/col.h"
#include "miscadmin.h"
#include "core/scan_types.h"
typedef struct SiftIinSet SiftIinSet;
#define sift_f2_iin_set_new ((SiftIinSet *(*)(const SiftColPred *p)) sift_vtbl_f2_agg_host[42])
#define sift_f2_iin_set_free ((void (*)(SiftIinSet *set)) sift_vtbl_f2_agg_host[41])
#define sift_f2_iin_test ((SiftLikeVerdict (*)(const SiftIinSet *set, const char *s, uint32 len)) sift_vtbl_f2_agg_host[43])
#define sift_f2_iin_dict ((uint32 (*)(const SiftColPred *p, uint32 n, const uint32 *off, const uint8 *bytes, uint64 *yes, uint64 *maybe)) sift_vtbl_f2_agg_host[40])
typedef enum Verdict
{
	V_NO,
	V_YES,
	V_MAYBE
} Verdict;
typedef struct SiftPredSet
{
	MemoryContext cx;
	Size	   *remaining;
	bool		sorted;
	bool		built;
	bool		has_nan;
	bool		needle_built;
	uint32		mask;
	int64	   *ivals;
	uint32		nivals;
	uint32	   *slots;			/* the place in vals plus one, 0: empty */
	struct SiftIinSet *iin;
	SiftLikeNeedle needle;		/* compiled once for CONTAINS / NOTCONTAINS / ICONTAINS */
} SiftPredSet;
#define sift_f2_pred_i64_set ((const int64 *(*)(SiftPredSet *ps, const SiftColPred *p, uint32 *n)) sift_vtbl_f2_agg_host[46])
#define sift_f2_in_i64 ((bool (*)(SiftPredSet *ps, const SiftColPred *p, int64 v)) sift_vtbl_f2_agg_host[44])
#define sift_f2_pred_sets_alloc ((SiftPredSet *(*)(MemoryContext cx, int n, Size budget)) sift_vtbl_f2_agg_host[47])
#define sift_f2_pred_sets_new ((SiftPredSet *(*)(MemoryContext cx, int n)) sift_vtbl_f2_agg_host[48])
#define sift_f2_net_lane_preds ((int (*)(const SiftColDef *defs, SiftColPred *preds, int n)) sift_vtbl_f2_agg_host[45])
typedef struct SiftScanCostIn
{
	double		seq_page_cost;
	double		random_page_cost;	/* 0: same as seq_page_cost */
	double		shared_buffers;		/* pages; 0: no buffer-pool spillover pricing */
	double		cpu_operator_cost;
	double		cpu_index_tuple_cost;
	double		block_size;
	double		total_rows;		/* the live rows of the index */
	double		total_bytes;	/* what the parts of the index take */
	double		total_granules;
	double		parts_surv;		/* the parts the time window leaves */
	double		f_prune;		/* the share of the granules the marks and the window leave */
	double		sel;			/* the share of the rows that pass every qual */
	double		filt_ops;		/* operators per row on the filter columns */
	int			n_rest;			/* the columns read for the rows that pass them */
	double		filt_share;		/* of the bytes of a row: those of the filter columns, and of the others read */
	double		rest_share;
	double		sel_lead;		/* what the most selective filter on a chunk leaves of the rows it is run on */
	double		io_reuse;		/* (0, 1]: the share of the page reads the pages of an earlier loop do not save (1 for one loop) */
	bool		index_only;
	bool		rescan;			/* a probe of a nested loop: the index is open and its plan read, only the parts are opened again */
} SiftScanCostIn;
typedef struct SiftScanCost
{
	double		startup;
	double		total;
	double		bytes_read;
	double		rows_read;
} SiftScanCost;
#define sift_scattered_in_hit ((double (*)(double sel)) sift_vtbl_f2_storage_host[11])
#define sift_scan_cost_of ((void (*)(const SiftScanCostIn *in, SiftScanCost *out)) sift_vtbl_f2_storage_host[10])
#include "col/pg.h"
#include "access/attnum.h"
#include "nodes/bitmapset.h"
typedef struct SiftDerivedListHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	Oid			entity_relid, entity_jrnl_oid;
	RelFileLocator entity_rel_loc, entity_jrnl_loc;
	SiftConnStamp entity_stamp;
	Oid			lookup_relid, lookup_jrnl_oid;
	RelFileLocator lookup_rel_loc, lookup_jrnl_loc;
	SiftConnStamp lookup_stamp;
	int16		fk_leaf, list_group1, bypass_leaf;
	uint16		n_out;
	int16		raw_key_leaf[2];
	AttrNumber	out_attnum[2];
	AttrNumber	entity_pk_attnum, entity_attr_attnum, lk_attr_attnum, lk_key_attnum[2];
	uint32		where_str_off, where_str_len;
	uint32		dict_off[2], dict_len[2];
	uint32		preagg_off, preagg_len;
} SiftDerivedListHdr;
StaticAssertDecl(sizeof(SiftDerivedListHdr) == 168, "SiftDerivedListHdr must be 168 bytes");
StaticAssertDecl(offsetof(SiftDerivedListHdr, magic) == 0, "SiftDerivedListHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftDerivedListHdr, version) == 4, "SiftDerivedListHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftDerivedListHdr, preagg_off) == 156, "SiftDerivedListHdr.preagg_off at offset 156");
StaticAssertDecl(offsetof(SiftDerivedListHdr, preagg_len) == 160, "SiftDerivedListHdr.preagg_len at offset 160");
typedef struct SiftDerivedListRefSpan
{
	uint32		off;
	uint32		len;
} SiftDerivedListRefSpan;
struct SiftLookupDepsHdr;
struct SiftLookupDepsSlot;
struct SiftLookupRawCubePart;
typedef struct SiftDerivedListPart
{
	MemoryContext cx;
	Relation    source;
	const SiftPart *part;
	SiftDerivedListHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	struct SiftLookupRawCubePart *raw_cube;
	char	   *where;
	const uint8 *dependent;
	const SiftDerivedListRefSpan *refs;
	const char *ref_data;
	const struct SiftLookupDepsHdr *deps_v2_hdr;
	const struct SiftLookupDepsSlot *deps_v2_slots;
	const char *deps_v2_data;
	uint64		deps_v2_len;
	uint32		deps_pool_nstrings;
	const uint32 *deps_pool_offs;
	const char *deps_pool_bytes;
	const char *rdep_data;
	uint64		rdep_len;
	uint8	   *rdep_dirty_bm;
	bool		rdep_dirty_ready;
	bool		lookup_stale;
	bool		mvcc_cached;
	bool		has_raw_cube;
	bool		raw_cube_loaded;
	bool		deps_loaded;
} SiftDerivedListPart;
extern SiftDerivedListPart *sift_derived_list_open_query(Relation rel, const SiftPart *part);
extern void sift_derived_list_load_deps(SiftDerivedListPart *dlp);
extern void sift_derived_list_close(SiftDerivedListPart *dlp);
struct SiftDerivedListCache;
extern bool sift_derived_list_mvcc_bypass(const SiftDerivedListPart *dlp, Snapshot snap);
extern bool sift_derived_list_mvcc_ok(const SiftDerivedListPart *dlp, Snapshot snap);
extern void sift_derived_list_unlock(const SiftDerivedListPart *dlp);
#define SIFT_LDEP_HDR_BYPASS_ONLY	UINT16_C(1)
#define SIFT_LDEP_HDR_REFS_POOLED	UINT16_C(8)
#define SIFT_LDEP_CODEC_PACKED_OFF	UINT16_C(2)
#define SIFT_LDEP_SLOT_BYPASS		UINT32_C(1)
typedef struct SiftLookupDepsHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint32		directory_off;
	uint64		spec;
	uint64		data_bytes;
} SiftLookupDepsHdr;
typedef struct SiftLookupDepsSlot
{
	int64		fk_min;
	int64		fk_max;
	uint64		fk_bloom;
	uint64		map_bloom;
	uint32		nfks;
	uint32		nmaps;
	uint32		fk_off;
	uint32		map_off;
	uint32		refs_off;
	uint32		refs_len;
	uint16		fk_codec;
	uint16		map_codec;
	uint32		flags;
} SiftLookupDepsSlot;
StaticAssertDecl(sizeof(SiftLookupDepsHdr) == 32, "SiftLookupDepsHdr must be 32 bytes");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, magic) == 0, "SiftLookupDepsHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, version) == 4, "SiftLookupDepsHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, directory_off) == 12, "SiftLookupDepsHdr.directory_off at offset 12");
StaticAssertDecl(sizeof(SiftLookupDepsSlot) == 64, "SiftLookupDepsSlot must be 64 bytes");
StaticAssertDecl(offsetof(SiftLookupDepsSlot, fk_bloom) == 16, "SiftLookupDepsSlot.fk_bloom at offset 16");
StaticAssertDecl(offsetof(SiftLookupDepsSlot, flags) == 60, "SiftLookupDepsSlot.flags at offset 60");
typedef struct SiftLookupDepsPoolTrailer
{
	uint64		pool_off;
	uint64		pool_len;
} SiftLookupDepsPoolTrailer;
StaticAssertDecl(sizeof(SiftLookupDepsPoolTrailer) == 16, "SiftLookupDepsPoolTrailer must be 16 bytes");
typedef struct SiftDerivedGranDeps
{
	int64		fk_min;
	int64		fk_max;
	uint64		fk_bloom;
	uint64		map_bloom;
	uint32		n_fks;
	uint32		n_maps;
} SiftDerivedGranDeps;
typedef struct SiftLookupDirtyKey
{
	SiftConnStamp entity_stamp;
	SiftConnStamp lookup_stamp;
} SiftLookupDirtyKey;
typedef struct SiftLookupDirtyView
{
	SiftLookupDirtyKey key;
	bool		entity_exact;
	bool		entity_unkeyed_add;
	bool		entity_unchanged;
	bool		lookup_exact;
	bool		lookup_unchanged;
	SiftConnKeys entity_ids;
	SiftConnKeys map_hashes;
	uint64		entity_bloom_union;
	uint64		map_bloom_union;
} SiftLookupDirtyView;
#define sift_lookup_deps_pruned ((bool (*)(const SiftDerivedListPart *dlp, uint32 g, const SiftLookupDirtyView *dirty, uint64 *refs_off, bool *corrupt)) sift_vtbl_f2_scope_host_pg[60])
typedef struct SiftGranDepsBuf
{
	int64	   *fks;
	uint32		n_fks;
	uint32		cap_fks;
	int64	   *maps;
	uint32		n_maps;
	uint32		cap_maps;
} SiftGranDepsBuf;
#define sift_gran_deps_add_fk ((void (*)(SiftGranDepsBuf *buf, int64 fk)) sift_vtbl_f2_scope_host_pg[53])
#define sift_gran_deps_add_map ((void (*)(SiftGranDepsBuf *buf, int64 map_hash)) sift_vtbl_f2_scope_host_pg[54])
#define sift_gran_deps_finish ((uint64 (*)(SiftGranDepsBuf *buf, SiftDerivedGranDeps *hdr)) sift_vtbl_f2_scope_host_pg[55])
struct SiftPart;
struct SiftDerivedListCache;
struct SiftDerivedListBuildView;
struct SiftListLookupSource;
extern const char *sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules);
#define sift_deps_sec_validate_spec ((const char *(*)(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec)) sift_vtbl_f2_scope_host_pg[4])
typedef struct SiftDepsRefRec
{
	int64		fk;
	const char *key[2];
	uint32		key_len[2];		/* PG_UINT32_MAX when NULL */
	const char *out[2];
	uint32		out_len[2];		/* PG_UINT32_MAX when NULL */
} SiftDepsRefRec;
typedef struct SiftDepsRefIter
{
	const uint8 *ptr;
	const uint8 *end;
	bool		pooled;
	uint16		n_out;
	int64		prev_fk;
	uint32		pool_nstrings;
	const uint32 *pool_offs;
	const char *pool_bytes;
} SiftDepsRefIter;
#define sift_deps_pool_parse ((const char *(*)(const void *sec, uint64 dir_end, uint64 data_bytes, bool check_monotonic, uint64 *pool_off_out, uint32 *nstrings_out, const uint32 **offs_out, const char **bytes_out)) sift_vtbl_f2_storage_host_pg[46])
#define sift_deps_ref_iter_init ((void (*)(SiftDepsRefIter *it, const char *refs_ptr, uint32 refs_len, bool pooled, uint16 n_out, uint32 pool_nstrings, const uint32 *pool_offs, const char *pool_bytes)) sift_vtbl_f2_storage_host_pg[47])
#define sift_deps_ref_iter_next ((bool (*)(SiftDepsRefIter *it, SiftDepsRefRec *rec, bool *corrupt)) sift_vtbl_f2_storage_host_pg[48])
#define sift_lookup_granule_current_rdep ((bool (*)(const SiftDerivedListPart *src, uint32 g, struct SiftDerivedListCache *cache)) sift_vtbl_f2_scope_host_pg[61])
typedef struct SiftLookupDepsWriter SiftLookupDepsWriter;
#define sift_deps_writer_begin ((SiftLookupDepsWriter *(*)(uint32 ng, const SiftDerivedListHdr *h, uint64 mem_budget)) sift_vtbl_f2_storage_host_pg[50])
#define sift_deps_writer_add ((void (*)(SiftLookupDepsWriter *w, uint32 g, const SiftDerivedGranDeps *gd, const int64 *fks, const int64 *maps, const char *refs_data, uint32 refs_len)) sift_vtbl_f2_storage_host_pg[49])
#define sift_deps_writer_finish ((void (*)(SiftLookupDepsWriter *w, uint32 ng, struct SiftRdepBuilder *rdep, SiftSecInput *sec_out, bool *has_refs_out)) sift_vtbl_f2_storage_host_pg[51])
typedef enum SiftLookupStatus
{
	SIFT_LOOKUP_OK,
	SIFT_LOOKUP_BUSY,
	SIFT_LOOKUP_BIND,
	SIFT_LOOKUP_PREDICATE,
	SIFT_LOOKUP_JOURNAL,
	SIFT_LOOKUP_SNAPSHOT,
	SIFT_LOOKUP_PROBE,
	SIFT_LOOKUP_CACHE
} SiftLookupStatus;
typedef struct SiftListLookupResolved
{
	Relation	heap[2];
	Relation	journal[2];
	Oid			unique;
	AttrNumber	entity_pk, entity_attr, lk_attr, key[2], out[2];
	int			fk, group, raw[2], bypass;
	List	   *qual;
	List	   *where_columns;
	Bitmapset  *where_value_atts;
	const char *where;
} SiftListLookupResolved;
typedef struct SiftListLookupSource
{
	Relation index;
	Relation base;
	const SiftColSchema *schema;
	const SiftListLookupDecl *decl;
} SiftListLookupSource;
extern bool sift_list_lookup_open_index(Oid oid, bool ddl, Relation *index);
extern bool sift_list_lookup_prepare_error(int code);
extern void sift_list_lookup_journal_alter(Relation index, Datum before);
extern void sift_list_lookup_ddl(const SiftListLookupSource *source);
extern bool sift_list_lookup_notnull_tautology(Relation lookup, const Node *clause);
extern Node *sift_list_lookup_simplify_notnull_coalesce(Relation lookup, Node *expr);
extern bool sift_list_lookup_predicate(Relation index, Relation lookup, const char *text, List **qual);
extern const char *sift_list_lookup_option(Relation index);
extern SiftListLookupSource sift_list_lookup_source(Relation index);
extern void sift_list_lookup_validate(const char *value);
#endif /* SIFT_COL_F2_FFI_H */
