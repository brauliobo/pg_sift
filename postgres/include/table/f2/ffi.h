#ifndef SIFT_TABLE_F2_FFI_H
#define SIFT_TABLE_F2_FFI_H
extern void (*const sift_vtbl_table_f2[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
#include "postgres.h"
#include "access/multixact.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "port/pg_bitutils.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "storage/lock.h"
#include "utils/rel.h"
#include "common/hashfn.h"
#include "utils/dsa.h"
#include "storage/lmgr.h"
#include "core/pg.h"
#define SIFT_ROWLOCK_PARTITIONS		256
#define SIFT_ROWLOCK_INLINE_MAX		8
#define SIFT_ROWLOCK_BUCKETS		64	/* entries a stripe holds in the table; the ones past them are chunks of the area (f2_lock_ovf.h) */
#define SIFT_ROWLOCK_PREPARE_HELD	(UINT16_C(1) << 5)	/* a holder or the updater is a prepared transaction: reclaimed when it ends */
#define SIFT_ROWLOCK_STAGED_INSERT	(UINT16_C(1) << 6)	/* the row is in the stage of its inserter (updater_fxid), not in a part yet (table/f2/spec.h) */
typedef struct SiftRowLockKey
{
	RelFileLocator locator;
	uint32		pad;			/* zero: the key is compared and hashed as bytes */
	uint64		tid;			/* (virtual block << 16) | offset */
} SiftRowLockKey;
typedef struct SiftRowLockHolder
{
	TransactionId xid;			/* the (sub)transaction that took the lock */
	SubTransactionId subxid;
} SiftRowLockHolder;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockEntry
{
	SiftRowLockKey key;			/* 0..23 */
	uint16		flags;			/* 24: SIFT_ROWLOCK_* */
	uint16		nholders;		/* 26 */
	uint32		spec_token;		/* 28 */
	uint64		updated_tid;	/* 32: the successor, or the moved-partitions address */
	FullTransactionId updater_fxid;	/* 40 */
	CommandId	updater_cid;	/* 48 */
	uint32		holder_modes;	/* 52: 2 bits of LockTupleMode for each of the holders */
	MultiXactId overflow_mxid;	/* 56: the holders past SIFT_ROWLOCK_INLINE_MAX */
	uint32		delta_ver;		/* 60: column deltas the row had while the entry lived */
	SiftRowLockHolder holders[SIFT_ROWLOCK_INLINE_MAX];	/* 64..127 */
} SiftRowLockEntry;
StaticAssertDecl(sizeof(SiftRowLockEntry) == 128, "SiftRowLockEntry must occupy 128 bytes");
StaticAssertDecl(offsetof(SiftRowLockEntry, delta_ver) == 60, "delta_ver sits at byte 60 of the entry");
typedef struct SiftRowLockStripe
{
	SiftRowLockEntry entries[SIFT_ROWLOCK_BUCKETS];
} SiftRowLockStripe;
#define SIFT_F2_ROW_2PC_LOCK_BLKNO	0xFFFFF810U		/* between the F2 locks and the compaction locks of core/pg.h */
StaticAssertDecl(SIFT_F2_ROW_2PC_LOCK_BLKNO > 0xFFFFF803U && SIFT_F2_ROW_2PC_LOCK_BLKNO < 0xFFFFFC00U, "the 2PC row lock block is between the F2 locks and the compaction locks");
typedef struct SiftMxMembers
{
	MultiXactId mx;				/* InvalidMultiXactId: nothing read */
	MultiXactMember *members;
	bool	   *running;		/* each member ran when the members were read */
	int			n;
} SiftMxMembers;
extern MultiXactId sift_mx_lowered(const SiftMxMembers *s, TransactionId xid, int keep_mode);
#define SIFT_ROWLOCK_CHUNK_ENTRIES	63
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockChunk
{
	dsa_pointer next;			/* the chunk below; every chunk but the head is full */
	uint32		n;
	uint8		tags[SIFT_ROWLOCK_CHUNK_ENTRIES + 1];	/* sift_rowlock_tag of the key of each entry, in the line of the header: a find reads one line of a chunk that does not hold the key */
	SiftRowLockEntry entries[SIFT_ROWLOCK_CHUNK_ENTRIES];
} SiftRowLockChunk;
StaticAssertDecl(sizeof(SiftRowLockChunk) <= 8192, "a chunk is one allocation of the largest size class of the area");
StaticAssertDecl(offsetof(SiftRowLockChunk, entries) == PG_CACHE_LINE_SIZE, "the tags of a chunk share the line of its header");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockStripeHdr
{
	LWLock		lock;
	pg_atomic_uint32 total_n;	/* the entries of the stripe, in the table and in the chunks: written under the lock, read without it for the stripe that has none */
	uint16		table_n;		/* the entries in use of the table of the stripe */
	dsa_pointer overflow;		/* the head chunk of the stripe, or InvalidDsaPointer */
	uint8		tags[SIFT_ROWLOCK_BUCKETS];	/* sift_rowlock_tag of the key of each entry of the table */
} SiftRowLockStripeHdr;
StaticAssertDecl(sizeof(SiftRowLockStripeHdr) == PG_CACHE_LINE_SIZE, "the header of a stripe is one cache line");
typedef struct SiftRowLockTable
{
	SiftRowLockStripe stripes[SIFT_ROWLOCK_PARTITIONS];
	SiftRowLockStripeHdr hdr[SIFT_ROWLOCK_PARTITIONS];
	LWLock		area_lock pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 area_handle pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the DSM handle, written under area_lock with a barrier, read with one; the area is made once and lives as long as the server */
	LWLock		grow_lock[SIFT_ROWLOCK_PARTITIONS];	/* the holders past the room of an entry of the stripe grow its MultiXactId one at a time (f2_lock_mxid.h) */
	pg_atomic_uint64 kept[SIFT_ROWLOCK_PARTITIONS];	/* the oldest updater of a committed update a stripe with chunks keeps (a FullTransactionId, 0: none), written under the stripe lock */
	pg_atomic_uint32 chunks_out;	/* the chunks the area gave and was not given back */
} SiftRowLockTable;
#define SIFT_LOCK_REL_KEY_BLKNO		0xFFFFD000U		/* the key block of the whole relation (the row block is SIFT_LOCK_REL_BULK_BLKNO) */
#define SIFT_LOCK_PART_KEY_BASE		0xFFFFD001U		/* the key block of one partition, the row block of which is SIFT_LOCK_PART_ESC_BLKNO */
StaticAssertDecl(SIFT_LOCK_PART_KEY_BASE + SIFT_LOCK_PART_ESC_SLOTS <= SIFT_LOCK_REL_BULK_BLKNO, "the key blocks end before the row blocks of the escalation");
StaticAssertDecl(SIFT_LOCK_REL_KEY_BLKNO >= 0xFFFF0000U, "the key blocks are above the blocks of a relation");
#define SIFT_ROWLOCK_REL_ROW_CAP	32768	/* rows of one relation, over all its partitions, before the heaviest partition is held, fewer where sift.backend_cache_kb is small */
#define SIFT_ROWLOCK_PART_TO_REL_AT	16		/* partitions of one relation held before the relation is */
#define SIFT_FAST_SHARDS 16
#define SIFT_ESC_STRIPES			16
#define SIFT_ESC_BUCKETS			256
typedef struct pg_attribute_aligned(64) SiftPartEscEntry
{
	RelFileLocator locator;		/* 12 */
	uint32		pad0;
	uint64		part_id;		/* SIFT_ESC_PART_ALL: the relation */
	TransactionId top_xid;
	TransactionId sub_eff_xid;	/* the (sub)transaction that took the lock */
	SubTransactionId subxid;
	uint8		mode;			/* LockTupleMode */
	uint8		flags;
	uint16		pad1;
	uint8		reserved[24];
} SiftPartEscEntry;
StaticAssertDecl(sizeof(SiftPartEscEntry) == 64, "SiftPartEscEntry must occupy one cache line");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftEscStripeHdr
{
	LWLock		lock;
	pg_atomic_uint32 coarse_active;
	uint32		n;
} SiftEscStripeHdr;
StaticAssertDecl(sizeof(SiftEscStripeHdr) == PG_CACHE_LINE_SIZE, "the header of a stripe of the directory is one cache line");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftFastCounts
{
	pg_atomic_uint32 active[SIFT_ESC_STRIPES];
} SiftFastCounts;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockShmLayout
{
	SiftRowLockTable rows;
	SiftEscStripeHdr esc[SIFT_ESC_STRIPES];
	SiftFastCounts fast[SIFT_FAST_SHARDS];
	pg_atomic_uint32 prepared_epoch;	/* the PREPAREs of transactions that held row locks: a backend that found no prepared one asks again when it moved */
	uint32		esc_buckets;
	pg_atomic_uint64 dir_overflows;		/* DIR_PUBLISH stripe-full fallback count */
} SiftRowLockShmLayout;
StaticAssertDecl(sizeof(SiftRowLockShmLayout) % PG_CACHE_LINE_SIZE == 0, "SiftRowLockShmLayout must end on a cache line");
extern void sift_esc_init(void);
#ifdef SIFT_TESTING
extern int	sift_test_esc_buckets;
#endif
#define sift_rowlock_spill_reset ((void (*)(void)) sift_vtbl_table_host_pg[12])
#include "col/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "core/f2/meta.h"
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
extern void sift_tbl_f2_paths_changed(Relation rel);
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
extern void sift_tbl_f2_flush_all_slabs(Relation rel);
extern void sift_tbl_f2_ddl_before(Relation rel, AlterTableStmt *stmt);
extern void sift_tbl_f2_ddl_after(Relation rel, Node *parsetree);
#define sift_tbl_f2_apply_key_order ((void (*)(Relation rel, SiftF2Store *store)) sift_vtbl_table_host_pg[30])
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_headered_strings;
#endif
extern bool sift_tbl_f2_option_check_set(Relation rel, const char *name, const char *value, const char **why);
extern bool sift_tbl_f2_option_known(const char *name);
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
extern SiftPendDelIndex *sift_tbl_f2_pending_index_head(Relation rel, uint64 part_id, BlockNumber pd_head, Snapshot snap);
#define sift_tbl_f2_fetch_filter_page ((int (*)(IndexFetchTableData *fetch, Snapshot snap, BlockNumber vblock, uint64 *offmask)) sift_vtbl_table_host_pg[33])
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
#define sift_tbl_f2_scan_begin ((TableScanDesc (*)(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags)) sift_vtbl_table_host_pg[43])
extern void sift_tbl_f2_scan_end(TableScanDesc scan);
#define sift_tbl_f2_scan_rescan ((void (*)(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat, bool allow_sync, bool allow_pagemode)) sift_vtbl_table_host_pg[47])
#define sift_tbl_f2_scan_getnextslot ((bool (*)(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)) sift_vtbl_table_host_pg[45])
#define sift_tbl_f2_scan_set_tidrange ((void (*)(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid)) sift_vtbl_table_host_pg[51])
#define sift_tbl_f2_scan_getnextslot_tidrange ((bool (*)(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)) sift_vtbl_table_host_pg[46])
#define sift_tbl_f2_parallelscan_estimate ((Size (*)(Relation rel)) sift_vtbl_table_host_pg[39])
extern Size sift_tbl_f2_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_f2_parallelscan_reinitialize(Relation rel, ParallelTableScanDesc pscan);
extern struct IndexFetchTableData *sift_tbl_f2_index_fetch_begin(Relation rel SIFT_TAM_FLAGS_PARAM);
extern void sift_tbl_f2_index_fetch_reset(struct IndexFetchTableData *data);
extern void sift_tbl_f2_index_fetch_end(struct IndexFetchTableData *data);
#define sift_tbl_f2_index_fetch_tuple ((bool (*)(struct IndexFetchTableData *scan, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, bool *call_again, bool *all_dead)) sift_vtbl_table_host_pg[38])
#define sift_tbl_f2_fetch_order ((uint64 (*)(struct IndexFetchTableData *scan, const ItemPointerData *tid)) sift_vtbl_table_host_pg[34])
#define sift_tbl_f2_fetch_row_scoped ((bool (*)(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot)) sift_vtbl_table_host_pg[35])
extern bool sift_tbl_f2_tuple_tid_valid(TableScanDesc scan, ItemPointer tid);
#define sift_tbl_f2_tuple_get_latest_tid ((void (*)(TableScanDesc scan, ItemPointer tid)) sift_vtbl_table_host_pg[53])
#define sift_tbl_f2_tuple_satisfies_snapshot ((bool (*)(Relation rel, TupleTableSlot *slot, Snapshot snapshot)) sift_vtbl_table_host_pg[55])
#define sift_tbl_f2_index_delete_tuples ((TransactionId (*)(Relation rel, TM_IndexDeleteOp *delstate)) sift_vtbl_table_host_pg[36])
#if PG_VERSION_NUM >= 180000
#define sift_tbl_f2_scan_bitmap_next_tuple ((bool (*)(TableScanDesc scan, TupleTableSlot *slot, bool *recheck, uint64 *lossy_pages, uint64 *exact_pages)) sift_vtbl_table_host_pg[44])
#endif
#define sift_tbl_f2_scan_sample_next_block ((bool (*)(TableScanDesc scan, struct SampleScanState *scanstate)) sift_vtbl_table_host_pg[48])
#define sift_tbl_f2_scan_sample_next_tuple ((bool (*)(TableScanDesc scan, struct SampleScanState *scanstate, TupleTableSlot *slot)) sift_vtbl_table_host_pg[49])
extern void sift_tbl_f2_tuple_insert(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate);
extern void sift_tbl_f2_tuple_insert_speculative(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate, uint32 specToken);
extern void sift_tbl_f2_tuple_complete_speculative(Relation rel, TupleTableSlot *slot, uint32 specToken, bool succeeded);
extern void sift_tbl_f2_multi_insert(Relation rel, TupleTableSlot **slots, int nslots, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate);
#define sift_tbl_f2_tuple_delete ((TM_Result (*)(Relation rel, ItemPointer tid, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool changingPart)) sift_vtbl_table_host_pg[52])
#define sift_tbl_f2_tuple_update ((TM_Result (*)(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes)) sift_vtbl_table_host_pg[56])
#define sift_tbl_f2_tuple_lock ((TM_Result (*)(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, CommandId cid, LockTupleMode mode, LockWaitPolicy wait_policy, uint8 flags, TM_FailureData *tmfd)) sift_vtbl_table_host_pg[54])
extern void sift_tbl_f2_finish_bulk_insert(Relation rel, SiftTamOptions options);
extern void sift_tbl_f2_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy);
extern void sift_tbl_f2_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy, bool explicit_maintain);
extern void sift_tbl_f2_fold_col_deltas(Relation rel, const char *operation);
#define sift_tbl_f2_scan_analyze_next_block ((bool (*)(TableScanDesc scan, ReadStream *stream)) sift_vtbl_table_host_pg[41])
extern bool sift_tbl_f2_scan_analyze_next_tuple(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *liverows, double *deadrows, TupleTableSlot *slot);
#define sift_tbl_f2_rewrite_rows ((double (*)(Relation OldTable, Relation NewTable, TransactionId OldestXmin)) sift_vtbl_table_host_pg[40])
extern Datum sift_upgrade_table(PG_FUNCTION_ARGS);
#include "lib/stringinfo.h"
#include "storage/itemptr.h"
#include "core/runtime.h"
#include "core/f2/ffi.h"
#include "core/store/ops.h"
#include "access/xlogreader.h"
#include "storage/bufpage.h"
#include "core/cachebudget.h"
#include "storage/buf.h"
extern void sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid));
extern uint64 sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const struct SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);
typedef struct SiftColDeltaScan SiftColDeltaScan;
#define sift_col_delta_scan_set_view ((const struct SiftPlanSnapshot *(*)(SiftColDeltaScan *ds, const struct SiftPlanSnapshot *view)) sift_vtbl_table_host_pg[9])
extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);
extern bool sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain);
extern SiftColDeltaPartMap *sift_col_delta_load_map_pruned(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
														const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 manifest_ver, bool *settled);
extern void sift_col_delta_append_redo(XLogReaderState *r);
extern void sift_col_delta_append_desc(StringInfo buf, XLogReaderState *r);
typedef struct SiftCdCoverage
{
	uint64		part_gen;
	uint32		word_no;
	uint16		page_ordinal;
	uint16		flags;
	uint64		granules;
} SiftCdCoverage;
StaticAssertDecl(sizeof(SiftCdCoverage) == 24, "SiftCdCoverage must be 24 bytes");
typedef struct SiftCdCovHdr
{
	uint32		magic;
	uint32		ncov;
	uint32		cov_crc;
	uint32		flags;
} SiftCdCovHdr;
StaticAssertDecl(sizeof(SiftCdCovHdr) == 16, "SiftCdCovHdr must be 16 bytes");
typedef struct SiftParCdViewHdr
{
	uint32		magic;
	uint32		nentries;
	uint32		ncov;
	uint32		flags;
} SiftParCdViewHdr;
StaticAssertDecl(sizeof(SiftParCdViewHdr) == 16, "SiftParCdViewHdr must be 16 bytes");
struct SiftColDeltaDirEntry;
struct SiftPartTailView;
extern uint32 sift_par_cdview_append(StringInfo shared, const struct SiftPartTailView *tv);
extern const char *sift_cddir_chain_entries_cov(const SiftColDeltaAnchor *anchor,
												const SiftColDeltaPageReader *reader,
												struct SiftColDeltaDirEntry **entries,
												SiftCdCoverage **cov_out, uint32 *ncov_out,
												bool *cov_complete_out,
												BlockNumber **dir_blks, int *ndir);
#ifdef SIFT_TESTING
extern uint64 sift_test_cddir_v2_neg_hits;
extern uint64 sift_test_cddir_dsm_hits;
#endif
#define SIFT_CDDIR_CHAIN_MASK           UINT16_C(1)
#define SIFT_CDDIR_MAX_ENTRIES			250
typedef struct SiftColDeltaDirHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* SIFT_CDDIR_CHAIN_MASK */
	uint32		crc32c;			/* at SIFT_PAGE_CRC_OFF */
	uint32		part_id;
	uint32		nentries;		/* 1..SIFT_CDDIR_MAX_ENTRIES */
	uint32		total_delta_pages;	/* the data pages of the chain up to and with this directory page's entries */
	BlockNumber next_dir_blk;	/* the next older directory page, or InvalidBlockNumber */
	uint32		chain_mask;		/* InvalidBlockNumber in legacy headers */
	FullTransactionId min_xid;	/* the writers of the entries' pages */
	FullTransactionId max_xid;
} SiftColDeltaDirHdr;
StaticAssertDecl(sizeof(SiftColDeltaDirHdr) == 48, "SiftColDeltaDirHdr must be 48 bytes");
StaticAssertDecl(offsetof(SiftColDeltaDirHdr, crc32c) == SIFT_PAGE_CRC_OFF, "SiftColDeltaDirHdr.crc32c must sit at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(offsetof(SiftColDeltaDirHdr, min_xid) == 32, "SiftColDeltaDirHdr.min_xid must sit at byte 32");
typedef struct SiftColDeltaDirEntry
{
	BlockNumber blkno;			/* the SIFT_PT_COL_DELTA page */
	uint16		nrecs;
	uint16		flags;			/* SIFT_CDD_FLAG_* */
	uint64		part_gen;		/* the part every record of the page is for, 0 for several */
	uint32		granule_lo;		/* the granules the records name */
	uint32		granule_hi;
	uint64		attnum_bloom;	/* sift_cd_att_bit of every attribute a record patches */
} SiftColDeltaDirEntry;
StaticAssertDecl(sizeof(SiftColDeltaDirEntry) == 32, "SiftColDeltaDirEntry must be 32 bytes");
StaticAssertDecl(offsetof(SiftColDeltaDirEntry, part_gen) == 8, "SiftColDeltaDirEntry.part_gen must sit at byte 8");
StaticAssertDecl(offsetof(SiftColDeltaDirEntry, attnum_bloom) == 24, "SiftColDeltaDirEntry.attnum_bloom must sit at byte 24");
StaticAssertDecl(sizeof(SiftColDeltaDirHdr) + SIFT_CDDIR_MAX_ENTRIES * sizeof(SiftColDeltaDirEntry) <= SIFT_PAGE_PAYLOAD, "a full directory page must fit a page");
#define sift_cddir_page_widen_last ((void (*)(Page page, const SiftColDeltaBatch *b)) sift_vtbl_table_host_pg[5])
#define sift_cddir_page_init ((void (*)(Page page, uint64 gen, uint32 part_id, BlockNumber next_dir_blk, uint32 pages_before)) sift_vtbl_table_host_pg[3])
#define sift_cddir_page_append_batch ((void (*)(Page page, const SiftColDeltaDirEntry *ents, int n, uint32 expect_prev_total, FullTransactionId min_xid, FullTransactionId max_xid)) sift_vtbl_table_host_pg[1])
#define sift_cddir_page_check ((const char *(*)(const char *page)) sift_vtbl_table_host_pg[2])
#define sift_cddir_page_span ((const char *(*)(const char *page, int npages, bool newest, int *lo, int *hi)) sift_vtbl_table_host_pg[4])
extern const char *sift_cddir_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out);
#define sift_cddir_chain_entries ((const char *(*)(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir)) sift_vtbl_table_host_pg[0])
typedef struct SiftColDeltaDiskReader
{
	Relation	rel;
	uint32		part_id;
	uint64		snap_manifest_ver;
	uint32	   *head_mask;
} SiftColDeltaDiskReader;
extern uint32 sift_col_delta_head_mask(SiftColDeltaDiskReader *d, const SiftPartTailView *tv);
extern SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d);
extern BlockNumber sift_col_delta_data_head(SiftColDeltaDiskReader *disk, const SiftPartTailView *tv);
#define SIFT_XL_CDDIR_NEW_PAGE	(UINT16_C(1) << 0)	/* buf 0 is newly initialized with SiftXlCddirNewHdr */
#define SIFT_XL_CDDIR_HAS_TAIL	(UINT16_C(1) << 1)	/* buf 1 is SIFT_PT_PART_TAIL updated atomically */
#define SIFT_XL_CDDIR_V2_COV	(UINT16_C(1) << 8)	/* CDDIR v2 coverage records follow entries (uint32 ncov + SiftCdCoverage[ncov]) */
typedef struct SiftXlCddirAppend
{
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint32		prev_total_delta_pages;
	uint16		nentries;
	uint16		flags;
} SiftXlCddirAppend;
StaticAssertDecl(sizeof(SiftXlCddirAppend) == 24, "SiftXlCddirAppend must be 24 bytes");
typedef struct SiftXlCddirNewHdr
{
	uint64		gen;
	uint32		part_id;
	BlockNumber next_dir_blk;
	uint64		prefix;
} SiftXlCddirNewHdr;
StaticAssertDecl(offsetof(SiftXlCddirNewHdr, prefix) == 16, "legacy directory WAL header must be 16 bytes");
#include "executor/tuptable.h"
#include "access/genam.h"
#include "storage/bufmgr.h"
#include "utils/relcache.h"
typedef struct SiftRowPackHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* SIFT_RPACK_FLAG_* */
	uint16		ncols;			/* the columns of the part */
	uint16		rows_per_blk;	/* SIFT_ROW_PACK_ROWS */
	uint32		nblocks;
	uint32		nrows;
	uint32		dir_off;		/* from the start of the section to SiftRowPackBlockEntry[nblocks] */
	uint64		data_off;		/* from the start of the section to the blocks */
} SiftRowPackHdr;
StaticAssertDecl(sizeof(SiftRowPackHdr) == 32, "SiftRowPackHdr must be 32 bytes");
StaticAssertDecl(offsetof(SiftRowPackHdr, nblocks) == 12, "nblocks is at byte 12");
StaticAssertDecl(offsetof(SiftRowPackHdr, data_off) == 24, "data_off is at byte 24");
typedef struct SiftRowPackBlockEntry
{
	uint32		off_qwords;		/* from data_off, in 8-byte units */
	uint32		comp_len;		/* the bytes on disk (raw_len with the raw codec) */
	uint32		raw_len;
	uint16		nrows;			/* 1..SIFT_ROW_PACK_ROWS */
	uint16		codec_flags;	/* bits 0..3: SIFT_RPACK_CODEC_*; the others 0 */
} SiftRowPackBlockEntry;
StaticAssertDecl(sizeof(SiftRowPackBlockEntry) == 16, "SiftRowPackBlockEntry must be 16 bytes");
StaticAssertDecl(offsetof(SiftRowPackBlockEntry, raw_len) == 8, "raw_len is at byte 8");
StaticAssertDecl(offsetof(SiftRowPackBlockEntry, codec_flags) == 14, "codec_flags is at byte 14");
typedef struct SiftRowPackBlockEntryV2
{
	SiftRowPackBlockEntry base;
	uint32		crc32c;			/* CRC32C of base (16 B) + stored block bytes */
} SiftRowPackBlockEntryV2;
StaticAssertDecl(sizeof(SiftRowPackBlockEntryV2) == 20, "SiftRowPackBlockEntryV2 must be 20 bytes");
typedef struct SiftRowPackCol
{
	uint8		kind;
	uint8		width;
	uint16		pad16;
	uint32		pad32;
	int64		base;
} SiftRowPackCol;
StaticAssertDecl(sizeof(SiftRowPackCol) == 16, "SiftRowPackCol must be 16 bytes");
typedef struct SiftRowPackBlk SiftRowPackBlk;
#define sift_row_pack_read_block ((SiftRowPackBlk *(*)(Relation rel, const SiftPart *part, uint32 blk)) sift_vtbl_table_host_pg[11])
extern void sift_tbl_f2_cost_hook_init(void);
typedef struct SiftVacOrphanBatch SiftVacOrphanBatch;
extern bool sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *batch, ItemPointer itemptr);
typedef bool (*SiftF2PackedHit) (SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg);
typedef struct SiftF2PackedTry
{
	SiftF2PackedHit hit;
	void	   *arg;
	uint64		manifest_ver;
	bool		found;
} SiftF2PackedTry;
extern void sift_vac_order_chunks(const SiftPartDesc **chosen, int n, bool *attached);
typedef struct SiftScanWork
{
	uint64		windows, claims, skipped, reads, rewinds, rescans;
	uint32		parts, units;
	uint64		directory_pages, source_pages;
	Size		peak;
} SiftScanWork;
typedef struct SiftTblF2Prune SiftTblF2Prune;
#define sift_tbl_f2_scan_set_prune ((void (*)(TableScanDesc scan, const SiftTblF2Prune *prune)) sift_vtbl_table_host_pg[50])
extern const TupleTableSlotOps *sift_f2_slot_ops(void);
extern Datum sift_f2_slot_getattr_single(TupleTableSlot *slot, int attnum, bool *isnull);
extern Datum sift_f2_slot_patch_datum(const SiftF2Store *store, Form_pg_attribute att, SiftCellKind kind, uint8 scale, const SiftColDeltaPatch *p, MemoryContext cx);
extern void sift_f2_slot_set_want(TupleTableSlot *slot, const Bitmapset *want);
typedef struct ScanPartRef
{
	SiftPartitionEntry entry;
	SiftPartDesc desc;
	SiftPartTailView tail;
	uint64		manifest_ver;
	Size		cd_off;
} ScanPartRef;
typedef struct ScanUnit
{
	uint32		part_idx, first, n;
} ScanUnit;
#define SIFT_TBL_PAR_MAX_UNITS 32
typedef struct ScanWindow
{
	ScanPartRef parts[16];
	ScanUnit	units[SIFT_TBL_PAR_MAX_UNITS];
	int64		prefix[SIFT_TBL_PAR_MAX_UNITS + 1];
	int			nparts, n;
} ScanWindow;
typedef struct ScanRoot
{
	BlockNumber block;
	uint16		level;
	uint64		version;
} ScanRoot;
typedef struct UnitCursor
{
	BlockNumber children[SIFT_PARTDIR_MAX_LEVEL][SIFT_PARTDIR_INT_CAP];
	uint16		next[SIFT_PARTDIR_MAX_LEVEL + 1], count[SIFT_PARTDIR_MAX_LEVEL + 1];
	SiftPartitionEntry entries[SIFT_PARTDIR_LEAF_CAP];
	SiftPartTailView tail;
	SiftSourceCursor source;
	SiftSourcePage page;
	uint32		index;
	uint64		frozen;
	int			span;
	uint32		granule;
	bool		open, started, done;
} UnitCursor;
typedef struct SiftTblF2Parallel
{
	ParallelTableScanDescData base;
#if PG_VERSION_NUM < 180000
	uint64		_pg17_base_pad;
#endif
	LWLock		lock;
	ScanRoot	root;
	SiftScanWork work;
	UnitCursor	cursor;
	PGAlignedBlock image;
	bool		has_image;
	ScanWindow	window;
	int			next;
	uint32		taken;
	uint64		nfrozen;
	ScanPartRef frozen[FLEXIBLE_ARRAY_MEMBER];
} SiftTblF2Parallel;
StaticAssertDecl(offsetof(SiftTblF2Parallel, lock) == 24, "parallel scan lock offset must match Rust");
StaticAssertDecl(sizeof(SiftTblF2Parallel) <= 256 * 1024, "parallel scan scheduling exceeds 256 KiB");
StaticAssertDecl(sizeof(UnitCursor) + sizeof(ScanWindow) + 2 * BLCKSZ <= 64 * 1024, "scan scheduling exceeds 64 KiB");
struct SiftF2Store;
#define sift_vm_horizon_xid ((TransactionId (*)(FullTransactionId fx, FullTransactionId next)) sift_vtbl_table_f2[6])
typedef struct SiftVmOrphanPrep SiftVmOrphanPrep;
extern bool sift_tbl_vm_orphan_prep_reaped(ItemPointer itemptr, const SiftVmOrphanPrep *prep);
extern void sift_tbl_vm_orphan_dropping(Oid relid);
#endif /* SIFT_TABLE_F2_FFI_H */
