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
#include "core/sift.h"
#include "core/page.h"
#include "access/relscan.h"
#include "commands/vacuum.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/predicate.h"
#include "utils/snapshot.h"
#include "core/compat.h"
#include "core/runtime.h"
typedef Cost (*SiftTblFetchPrice) (PlannerInfo *root, const IndexPath *path, double rows, double correlation);
extern void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity,
									   double *correlation, double *pages, SiftTblFetchPrice price);
typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);
extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);
#define SIFT_TBL_RMGR_ID			152
#define SIFT_TBL_RMGR_NAME			"sift_table"
#define SIFT_TBL_LEGACY_RMGR_ID		RM_EXPERIMENTAL_ID
#define SIFT_TBL_LEGACY_RMGR_NAME	"sift_table_legacy"
#ifndef SIFT_TBL_LOG_MAX_BYTES
#define SIFT_TBL_LOG_MAX_BYTES		((uint64) (MaxAllocSize / 2))
#endif
typedef enum SiftTblOp
{
	SIFT_TBL_OP_INSERT,
	SIFT_TBL_OP_UPDATE,
	SIFT_TBL_OP_DELETE
} SiftTblOp;
extern void sift_tbl_init(void);
extern bool sift_tbl_rmgr_active(void);
extern bool sift_vm_rmgr_active(void);
extern Datum sift_tbl_rmgr_registered(PG_FUNCTION_ARGS);
extern bool sift_tbl_check_publication(Relation rel);
extern void sift_tbl_log_key(Relation rel, SiftTblOp op, MinimalTuple newrow, HeapTuple key);
extern HeapTuple sift_tbl_slot_old_key(Relation rel, TupleTableSlot *old);
extern Datum *sift_tbl_slot_values(TupleDesc desc, TupleTableSlot *slot);
extern void sift_tbl_slot_values_free(TupleDesc desc, TupleTableSlot *slot, Datum *values);
extern MinimalTuple sift_tbl_detoast_slot_tuple(Relation rel, TupleTableSlot *slot, bool *should_free);
struct SiftCheck;
typedef struct SiftTableFormatOps
{
	uint16		format_major;
	const char *name;
	const TableAmRoutine *tam;
	bool		stages_rows;
	Datum		(*slot_getattr_single) (TupleTableSlot *slot, int attnum, bool *isnull);
	bool		(*option_check_set) (Relation rel, const char *name, const char *value, const char **why);
	bool		(*options_unapplied) (Relation rel);
	bool		(*option_known) (const char *name);
	Datum		(*option_names) (void);
	char	   *(*option_default) (const char *name, const char **setting);
	void		(*ddl_before) (Relation rel, AlterTableStmt *stmt);
	void		(*ddl_after) (Relation rel, Node *parsetree);
	void		(*paths_changed) (Relation rel);
	void		(*paths_check) (Relation rel, AttrNumber attno, const char *spec);
	/* the rows of the virtual block of a table an index points into that the snapshot sees (core/visibility/visibility.c) */
	int			(*filter_page) (IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask);
	uint64		(*fetch_order) (IndexFetchTableData *fetch, const ItemPointerData *tid);
	/* the virtual blocks of a table, the block space its TIDs are handed out in */
	uint64		(*nvblocks) (Relation rel);
	bool		(*row_ends) (Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
	void		(*check) (struct SiftCheck *ck, Relation rel);
	void		(*dropping) (Oid relid);
} SiftTableFormatOps;
typedef struct SiftTblRelHeader
{
	const SiftTableFormatOps *ops;
} SiftTblRelHeader;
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
StaticAssertDecl(sizeof(SiftTblFetchHeader) <= 3 * sizeof(void *), "fetch header room");
static inline uint64
sift_tbl_fetch_order(IndexFetchTableData *fetch, const ItemPointerData *tid)
{
	return ((SiftTblFetchHeader *) fetch)->ops->fetch_order(fetch, tid);
}
extern const SiftTableFormatOps sift_tbl_f1_ops;
extern const SiftTableFormatOps sift_tbl_v2_ops;
extern void sift_tbl_f1_init(void);
extern void sift_tbl_v2_init(void);
extern void sift_tbl_utility_init(void);
extern const SiftTableFormatOps *sift_tbl_ops(Relation rel);
extern const SiftTableFormatOps *sift_tbl_ops_of_major(uint16 major);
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
extern bool sift_tbl_is_f1_oid(Oid relid);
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
