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
#include "core/extent.h"
#include "core/page.h"
#include "access/relscan.h"
#include "commands/vacuum.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/predicate.h"
#include "utils/snapshot.h"
#include "core/compat.h"
#include "core/runtime.h"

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
	ItemPointerSet(tid, (BlockNumber) (addr >> 16), (OffsetNumber) (addr & 0xFFFF));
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

extern void sift_tbl_track_reindex_build(Oid oid, bool concurrent);
extern bool sift_tbl_defer_derived_build(Oid oid);

extern void sift_concurrent_validation_remember(Relation heap, Relation index, TableScanDesc scan);
extern bool sift_concurrent_validation_start(Relation heap, Relation index);
extern void sift_concurrent_validation_arm(Relation heap);

#endif
