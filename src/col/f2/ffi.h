#ifndef SIFT_COL_F2_FFI_H
#define SIFT_COL_F2_FFI_H

#include "postgres.h"
#include "utils/rel.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/f2/par_part.h"
#include "col/am.h"
#include "core/host.h"
#include "col/f2/key/marks.h"
#include "col/granule/granule.h"
#include "access/htup_details.h"
#include "storage/bufpage.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/vm.h"
#include "core/granule_rows.h"
#include "col/f2/part/format.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/sink/sink.h"
#include "col/granule/filter.h"
#include "core/par/arena.h"
#include "col/f2/cache.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "col/f2/del/delvec.h"
#include "core/par/pin.h"
#include "col/f2/cube/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/scope.h"
#include "access/genam.h"
#include "col/f2/col_delta/idx.h"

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

/* The same for a worker: every array of the view is in the arena (until the caller rewinds it), false with *err when the column cannot be decoded (col/granule/a.h).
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

#endif
