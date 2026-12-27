#ifndef SIFT_TABLE_FFI_H
#define SIFT_TABLE_FFI_H

#include "postgres.h"
#include "nodes/pathnodes.h"
#include "access/genam.h"
#include "access/rmgr.h"
#include "core/host.h"
#include "access/htup.h"
#include "executor/tuptable.h"
#include "fmgr.h"
#include "utils/memutils.h"
#include "utils/relcache.h"
#include "access/tableam.h"
#include "col/f2/store/store.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/extent.h"
#include "core/page.h"
#include "access/relscan.h"
#include "commands/vacuum.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/predicate.h"
#include "utils/snapshot.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/l0/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/pend.h"
#include "core/compat.h"
#include "core/f2/fsm/fsm.h"
#include "core/runtime.h"
#include "table/f2/lock/ffi.h"

/* the price of the rows of path (an index scan, an index-only scan, or the index of a bitmap), in cost units: rows fetched in the order the index gives them, whose
 * correlation with the table's order the index estimated */
typedef Cost (*SiftTblFetchPrice) (PlannerInfo *root, const IndexPath *path, double rows, double correlation);

/* The amcostestimate of the index's own access method, plus price of the rows the path fetches */
extern void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity,
									   double *correlation, double *pages, SiftTblFetchPrice price);

typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);

extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);

#define SIFT_TBL_RMGR_ID			152
#define SIFT_TBL_RMGR_NAME			"sift_table"
#define SIFT_TBL_LEGACY_RMGR_ID		RM_EXPERIMENTAL_ID
#define SIFT_TBL_LEGACY_RMGR_NAME	"sift_table_legacy"

/* The most a change record of a published table may hold (EXT-05): the log record is one allocation, and PostgreSQL refuses one past MaxAllocSize */
#ifndef SIFT_TBL_LOG_MAX_BYTES
#define SIFT_TBL_LOG_MAX_BYTES		((uint64) (MaxAllocSize / 2))
#endif

typedef enum SiftTblOp
{
	SIFT_TBL_OP_INSERT,
	SIFT_TBL_OP_UPDATE,
	SIFT_TBL_OP_DELETE
} SiftTblOp;

/* Registers the resource manager when pg_sift is preloaded (called from _PG_init) */
extern void sift_tbl_init(void);
/* sift._tbl_rmgr_registered() boolean: whether this server registered the resource managers, which only a preloaded library does */
extern bool sift_tbl_rmgr_active(void);
extern bool sift_vm_rmgr_active(void);
extern Datum sift_tbl_rmgr_registered(PG_FUNCTION_ARGS);
/* True when changes to rel must be logged for decoding; 0A000 when they must but pg_sift is not preloaded */
extern bool sift_tbl_check_publication(Relation rel);
extern void sift_tbl_log_key(Relation rel, SiftTblOp op, MinimalTuple newrow, HeapTuple key);
/* The same for the slot of the old row, without forming a tuple of all its columns first (a wide value the identity does not name is never copied); always a new tuple, or NULL */
extern HeapTuple sift_tbl_slot_old_key(Relation rel, TupleTableSlot *old);
/* The values of slot: its own array, or a copy with every external TOAST value expanded (no TOAST table exists for this AM, and the table the pointer names may be gone when the record is decoded) */
extern Datum *sift_tbl_slot_values(TupleDesc desc, TupleTableSlot *slot);
/* Frees what sift_tbl_slot_values made for slot: the copy of the array and the values it expanded */
extern void sift_tbl_slot_values_free(TupleDesc desc, TupleTableSlot *slot, Datum *values);
/* The row of slot as a MinimalTuple with no external value in it; *should_free: the caller frees it */
extern MinimalTuple sift_tbl_detoast_slot_tuple(Relation rel, TupleTableSlot *slot, bool *should_free);

struct SiftCheck;

typedef struct SiftTableFormatOps
{
	uint16		format_major;
	const char *name;
	const TableAmRoutine *tam;
	bool		stages_rows;
	Datum		(*slot_getattr_single) (TupleTableSlot *slot, int attnum, bool *isnull);
	/* the per-table options of sift.table_set_option, table_reset_option and table_option_names; check_set and known are NULL for a format whose options table/f1/options.c keeps */
	bool		(*option_check_set) (Relation rel, const char *name, const char *value, const char **why);
	bool		(*options_unapplied) (Relation rel);
	bool		(*option_known) (const char *name);
	Datum		(*option_names) (void);
	/* the text of what a table of the format that sets none has for the option; setting: the name of the setting of the cluster that it follows, or NULL */
	char	   *(*option_default) (const char *name, const char **setting);
	/* the statements of table/utility.c, NULL for a format that has no use for them */
	void		(*ddl_before) (Relation rel, AlterTableStmt *stmt);
	void		(*ddl_after) (Relation rel, Node *parsetree);
	/* the rows of sift.table_paths of the table are about to change: what the table holds under its old declaration is written out, and its store is replaced in every backend; NULL for a format whose layout is read with the relcache entry */
	void		(*paths_changed) (Relation rel);
	/* sift.table_set_paths is about to declare spec for the jsonb column attno: a declaration the table could not open with is refused before it is stored */
	void		(*paths_check) (Relation rel, AttrNumber attno, const char *spec);
	/* the rows of the virtual block of a table an index points into that the snapshot sees (core/visibility/visibility.c) */
	int			(*filter_page) (IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask);
	/* where the row at an address lies, as a key that rows of one granule share the high bits of: fetching rows in the order of it reads each granule once; NULL for a format whose fetches are not dearer by their order */
	uint64		(*fetch_order) (IndexFetchTableData *fetch, const ItemPointerData *tid);
	/* the virtual blocks of a table, the block space its TIDs are handed out in */
	uint64		(*nvblocks) (Relation rel);
	/* the inserter of the row at an address and the deleter of the newest version its update chain reached, InvalidTransactionId while that version is live; false: no row is stored there */
	bool		(*row_ends) (Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
	/* the sift_table side of sift.check(): the problems of an open table, a row each */
	void		(*check) (struct SiftCheck *ck, Relation rel);
	/* a table is dropped in this transaction (any format's: the callback finds nothing of a table of another format); NULL for a format with nothing to note */
	void		(*dropping) (Oid relid);
} SiftTableFormatOps;

/* The first field of the relcache state (the amcache of the entry) of every sift_table */
typedef struct SiftTblRelHeader
{
	const SiftTableFormatOps *ops;
} SiftTblRelHeader;

/* The scan of every format starts with these: the descriptor, then the table of its format */
typedef struct SiftTblScanHeader
{
	TableScanDescData base;
	const SiftTableFormatOps *ops;
} SiftTblScanHeader;

typedef struct SiftTblFetchHeader
{
	IndexFetchTableData base;
	const SiftTableFormatOps *ops;
} SiftTblFetchHeader;
/* the Rust fetch states start with three words for this header */
StaticAssertDecl(sizeof(SiftTblFetchHeader) <= 3 * sizeof(void *), "fetch header room");

static inline uint64
sift_tbl_fetch_order(IndexFetchTableData *fetch, const ItemPointerData *tid)
{
	return ((SiftTblFetchHeader *) fetch)->ops->fetch_order(fetch, tid);
}

extern const SiftTableFormatOps sift_tbl_f1_ops;
extern const SiftTableFormatOps sift_tbl_v2_ops;

/* Registers the settings and the hooks of Format 1 and the callbacks of Format 2.0 (from sift_tbl_init) */
extern void sift_tbl_f1_init(void);
extern void sift_tbl_v2_init(void);

/* The hook of ALTER TABLE and SET SCHEMA on a table of a format that has callbacks for them */
extern void sift_tbl_utility_init(void);

/* The table of the relation, and of a format major */
extern const SiftTableFormatOps *sift_tbl_ops(Relation rel);
extern const SiftTableFormatOps *sift_tbl_ops_of_major(uint16 major);

/* The table of the relations a CREATE TABLE or TRUNCATE makes (core/ffi.h: sift_new_relation_format_major) */
extern const SiftTableFormatOps *sift_tbl_ops_for_new(void);

extern const TableAmRoutine *sift_tbl_routine(void);
extern bool sift_tbl_is_table(Relation rel);

static inline Datum
sift_tbl_slot_getattr(Relation rel, TupleTableSlot *slot, int attnum, bool *isnull)
{
	const SiftTableFormatOps *ops = sift_tbl_is_table(rel) ? sift_tbl_ops(rel) : NULL;

	return ops != NULL && ops->slot_getattr_single != NULL ? ops->slot_getattr_single(slot, attnum, isnull) : slot_getattr(slot, attnum, isnull);
}
/* A relation of the planner is a sift_table of Format 2.0 (the lock of the statement is held): its aggregates are the engine of Format 2.0's, never that of Format 1 */
extern bool sift_tbl_is_f2_oid(Oid relid);
/* A relation of the planner is a sift_table of Format 1, whose rows each fetch decodes again (table/f1/cost.c) */
extern bool sift_tbl_is_f1_oid(Oid relid);
/* An error unless rel is a sift_table */
extern void sift_tbl_require(Relation rel);
/* The table of a statement that inspects it, AccessShareLock held: a sift_table the role may maintain */
extern Relation sift_tbl_open_verifiable(Oid relid);

#ifndef SIFT_COLTAG_WIDE_BLOB
#define SIFT_COLTAG_WIDE_BLOB		0xFE
#endif

typedef struct SiftTblBlobRef
{
	uint32		magic;
	uint32		raw_len;
	uint32		stored_len;
	uint32		crc32c;			/* of the stored bytes */
	uint16		flags;
	uint16		nextents;
	uint32		pad;
	uint64		gen;			/* the generation of the pages: a page of an extent that was reused tells itself */
	SiftExtent	ext[FLEXIBLE_ARRAY_MEMBER];
} SiftTblBlobRef;

StaticAssertDecl(offsetof(SiftTblBlobRef, ext) == 32, "SiftTblBlobRef header is 32 bytes");

static inline uint64
sift_tbl_tid_pack(const ItemPointerData *tid)
{
	return ((uint64) ItemPointerGetBlockNumber(tid) << 16) | ItemPointerGetOffsetNumber(tid);
}

static inline void
sift_tbl_tid_unpack(ItemPointer tid, uint64 addr)
{
	ItemPointerSet(tid, (BlockNumber) ((addr & SIFT_PD_TID_MASK) >> 16), (OffsetNumber) (addr & 0xFFFF));
}

typedef struct SiftTblTidPool
{
	uint64		next_vblock;
	uint64		end_vblock;
	uint64		ensure_nrows;
	uint64		ensure_epoch;
	uint32		refill_vblocks;
	OffsetNumber next_off;
} SiftTblTidPool;

struct SiftTblBulkState;

/* The host-private part of a SiftF2Store of a table (SiftF2Store.host_data) */
typedef struct SiftTblF2Extra
{
	SiftTblTidPool pool;
	bool		initialized;
	bool		has_wide;		/* some attribute may hold a value over SIFT_TBL_WIDE_THRESHOLD */
	bool		has_unique;		/* a unique index: its check of a conflict must find a staged row of a running insert (sift_tbl_f2_publish_staged) */
	bool		has_exclusion;	/* an exclusion constraint: its check of a conflict reads the values of the row, so every staged row is written at once (sift_tbl_f2_publish_staged) */
	Bitmapset  *key_attrs;		/* the attributes of the unique and primary key indexes, for the lock mode of an UPDATE */
	Bitmapset  *hot_blocking_attrs;	/* the attributes of every index but the summarising ones: an UPDATE that changes one is no column delta */
	Bitmapset  *summarized_attrs;	/* the attributes of the summarising indexes (BRIN) */
	Bitmapset  *protected_attrs;	/* the attributes of the sort key and those with more than one leaf (sift_col_delta_protected_attrs) */
	struct SiftTblBulkState *bulk;	/* the cells and the memory of a bulk insert, made by the first one (f2_bulk_ins.c) */
	struct HTAB *path_parts;		/* the part_gens known to hold every leaf of the declared paths (f2_paths.c) */
	SiftSchemaDefaults *defaults;	/* the fast defaults and the dropped attributes of the tuple descriptor (f2_defaults_tbl.c); NULL: none */
} SiftTblF2Extra;

extern void sift_tbl_f2_paths_check(Relation rel, AttrNumber attno, const char *spec);

/* The declaration of paths of the table changes (table/ffi.h): the slabs and the stage, written under the old layout, become parts, and the stores are replaced */
extern void sift_tbl_f2_paths_changed(Relation rel);

/* Whether every part of the table has every leaf of its declared paths: until a rewrite has taken the parts written before the declaration out, a scan of the paths would read leaves they lack */
extern bool sift_tbl_f2_paths_ready(Relation rel, SiftF2Store *store);

typedef enum SiftColMapMode
{
	SIFT_CMAP_DIRECT = 0,
	SIFT_CMAP_MISSING = 1,
	SIFT_CMAP_WIDEN_N64 = 2,
	SIFT_CMAP_RECAST = 3
} SiftColMapMode;

typedef struct SiftF2ColMap
{
	uint16		cur_ncols;
	bool		has_missing;
	int			phys_ncols;		/* the columns the part has */
	int16	   *leaf_of_phys;	/* leaf_of_phys[c]: the leaf whose cells column c of the part holds, -1 where the current table has none (the inverse of phys_col) */
	int16	   *phys_col;
	SiftColMapMode *mode;
	uint8	   *old_scale;
	uint8	   *phys_kind;
	Datum	   *missing_val;
	bool	   *missing_null;
	SiftCell   *missing_cell;
} SiftF2ColMap;

/* SEC_SCHEMA_DEFAULTS of a part decoded (ERROR, data corrupted, when it is damaged); NULL when the part has none */

/* The identities of the columns a part is written with, for its SEC_SCHEMA (SiftPartSpec.col_ids, written by col/granule/part/write.c when the host is a table); made in the context of the store */

/* Writes every slab of the table out as parts: a schema change then meets no row staged under the old tuple descriptor */
extern void sift_tbl_f2_flush_all_slabs(Relation rel);

/* The statements around an ALTER TABLE, a RENAME or a SET SCHEMA of a table (the utility hook): the checks and the fence before, the publication guard after */
extern void sift_tbl_f2_ddl_before(Relation rel, AlterTableStmt *stmt);
extern void sift_tbl_f2_ddl_after(Relation rel, Node *parsetree);

extern void sift_tbl_f2_apply_key_order(Relation rel, SiftF2Store *store);

#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_headered_strings;
#endif

/* sift.table_set_option on a table of format major 2: the value checked (false, with why) and, for an option of Format 1, the notice that Format 2.0 ignores it (not while restoring a binary upgrade) */
extern bool sift_tbl_f2_option_check_set(Relation rel, const char *name, const char *value, const char **why);

/* sift.table_reset_option: the name is one of the documented options or of Format 1 (no notice: a script that resets what it set before is not told off) */
extern bool sift_tbl_f2_option_known(const char *name);

/* sift.table_option_names() of a table of format major 2: the documented options */
extern Datum sift_tbl_f2_option_names_array(void);
extern char *sift_tbl_f2_option_default(const char *name, const char **setting);

typedef struct SiftTblVis SiftTblVis;

struct SiftTblVis
{
	Relation	rel;
	Snapshot	snap;
	SiftXidCache xc;
	FullTransactionId snap_xmin;
	bool		serializable;	/* a row the snapshot cannot see may be a conflict out */
	uint64		pd_epoch;		/* of an MVCC snapshot: the epoch of its reads of the pending deletes (sift_pend_del_log), 0 for another kind */
	CommandId	pd_cid;			/* the command the epoch sees to: a snapshot moved to a later one checks again */
};

extern void sift_tbl_f2_vis_begin(SiftTblVis *v, Relation rel, Snapshot snap);

/* The pending deletes of the partition the snapshot sees, as an index (NULL: none) */
extern SiftPendDelIndex *sift_tbl_f2_pending_index_head(Relation rel, uint64 part_id, BlockNumber pd_head, Snapshot snap);

/* The rows of the virtual block whose offsets are set in offmask that the snapshot does not see are cleared from it (a BM25 index asks before it scores a row) */

extern int sift_tbl_f2_fetch_filter_page(IndexFetchTableData *fetch, Snapshot snap, BlockNumber vblock, uint64 *offmask);
extern uint64 sift_tbl_f2_nvblocks(Relation rel);

extern const TableAmRoutine sift_tbl_v2_methods;
extern const SiftTableFormatOps sift_tbl_v2_ops;

extern const TupleTableSlotOps *sift_tbl_f2_slot_callbacks(Relation rel);
extern void sift_tbl_f2_relation_set_new_filelocator(Relation rel, const RelFileLocator *newrlocator, char persistence, TransactionId *freezeXid, MultiXactId *minmulti);
extern void sift_tbl_f2_relation_nontransactional_truncate(Relation rel);
extern void sift_tbl_f2_relation_copy_data(Relation rel, const RelFileLocator *newrlocator);
extern void sift_tbl_f2_relation_copy_for_cluster(Relation OldTable, Relation NewTable, Relation OldIndex, bool use_sort, TransactionId OldestXmin, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xid_cutoff,
												  MultiXactId *multi_cutoff, double *num_tuples, double *tups_vacuumed, double *tups_recently_dead);
extern bool sift_tbl_f2_relation_needs_toast_table(Relation rel);
extern void sift_tbl_f2_relation_estimate_size(Relation rel, int32 *attr_widths, BlockNumber *pages, double *tuples, double *allvisfrac);
extern double sift_tbl_f2_index_build_range_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info, bool allow_sync, bool anyvisible, bool progress,
												 BlockNumber start_blockno, BlockNumber numblocks, IndexBuildCallback callback, void *callback_state, TableScanDesc scan);
extern void sift_tbl_f2_index_validate_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info, Snapshot snapshot, struct ValidateIndexState *state);

extern TableScanDesc sift_tbl_f2_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags);
extern void sift_tbl_f2_scan_end(TableScanDesc scan);
extern void sift_tbl_f2_scan_rescan(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat, bool allow_sync, bool allow_pagemode);
extern bool sift_tbl_f2_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot);
extern void sift_tbl_f2_scan_set_tidrange(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid);
extern bool sift_tbl_f2_scan_getnextslot_tidrange(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot);
extern Size sift_tbl_f2_parallelscan_estimate(Relation rel);
extern Size sift_tbl_f2_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_f2_parallelscan_reinitialize(Relation rel, ParallelTableScanDesc pscan);
extern struct IndexFetchTableData *sift_tbl_f2_index_fetch_begin(Relation rel SIFT_TAM_FLAGS_PARAM);
extern void sift_tbl_f2_index_fetch_reset(struct IndexFetchTableData *data);
extern void sift_tbl_f2_index_fetch_end(struct IndexFetchTableData *data);
extern bool sift_tbl_f2_index_fetch_tuple(struct IndexFetchTableData *scan, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, bool *call_again, bool *all_dead);
extern uint64 sift_tbl_f2_fetch_order(struct IndexFetchTableData *scan, const ItemPointerData *tid);

extern bool sift_tbl_f2_fetch_row_scoped(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot);
extern bool sift_tbl_f2_tuple_tid_valid(TableScanDesc scan, ItemPointer tid);
extern void sift_tbl_f2_tuple_get_latest_tid(TableScanDesc scan, ItemPointer tid);
extern bool sift_tbl_f2_tuple_satisfies_snapshot(Relation rel, TupleTableSlot *slot, Snapshot snapshot);
extern TransactionId sift_tbl_f2_index_delete_tuples(Relation rel, TM_IndexDeleteOp *delstate);
#if PG_VERSION_NUM >= 180000
extern bool sift_tbl_f2_scan_bitmap_next_tuple(TableScanDesc scan, TupleTableSlot *slot, bool *recheck, uint64 *lossy_pages, uint64 *exact_pages);
#endif
extern bool sift_tbl_f2_scan_sample_next_block(TableScanDesc scan, struct SampleScanState *scanstate);
extern bool sift_tbl_f2_scan_sample_next_tuple(TableScanDesc scan, struct SampleScanState *scanstate, TupleTableSlot *slot);

extern void sift_tbl_f2_tuple_insert(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate);
extern void sift_tbl_f2_tuple_insert_speculative(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate, uint32 specToken);
extern void sift_tbl_f2_tuple_complete_speculative(Relation rel, TupleTableSlot *slot, uint32 specToken, bool succeeded);
extern void sift_tbl_f2_multi_insert(Relation rel, TupleTableSlot **slots, int nslots, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate);
extern TM_Result sift_tbl_f2_tuple_delete(Relation rel, ItemPointer tid, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool changingPart);
extern TM_Result sift_tbl_f2_tuple_update(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait,
										  TM_FailureData *tmfd, LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes);
extern TM_Result sift_tbl_f2_tuple_lock(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, CommandId cid, LockTupleMode mode, LockWaitPolicy wait_policy,
										uint8 flags, TM_FailureData *tmfd);
extern void sift_tbl_f2_finish_bulk_insert(Relation rel, SiftTamOptions options);

extern void sift_tbl_f2_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy);
extern void sift_tbl_f2_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy, bool explicit_maintain);
/* Folds every column delta of the table into its parts before ALTER COLUMN TYPE changes the kind its records were written in; an error when one is still needed by a snapshot */
extern void sift_tbl_f2_fold_col_deltas(Relation rel, const char *operation);
extern bool sift_tbl_f2_scan_analyze_next_block(TableScanDesc scan, ReadStream *stream);
extern bool sift_tbl_f2_scan_analyze_next_tuple(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *liverows, double *deadrows, TupleTableSlot *slot);

/* The versions of OldTable (any format) that a snapshot may still read, written into the empty NewTable under an exclusive lock (sift.upgrade_table); returns their number */
extern double sift_tbl_f2_rewrite_rows(Relation OldTable, Relation NewTable, TransactionId OldestXmin);

extern Datum sift_upgrade_table(PG_FUNCTION_ARGS);

static inline SiftTblF2Extra *
sift_tbl_extra(const SiftF2Store *store)
{
	return (SiftTblF2Extra *) store->host_data;
}

#endif	/* SIFT_TABLE_FFI_H */
