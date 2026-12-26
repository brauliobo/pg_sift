/*
 * table/f1/table.h - the table access method sift_table (docs/COL-TAM.md): formats and the interfaces between its modules.
 *
 * A TID is (vblock, offset), offset 1..SIFT_TBL_MAX_OFF, vblock from the metapage counter, never reused.
 */
#ifndef SIFT_TABLE_H
#define SIFT_TABLE_H

#include "core/host.h"

#include "access/tableam.h"
#include "storage/read_stream.h"
#include "utils/snapshot.h"

#include "col/f1/enc/enc.h"
#include "col/f1/seg/seg.h"
#include "core/f1/store/store.h"
#include "core/f1/tomb/tomb.h"
#include "core/visibility/visibility.h"
#include "table/dispatch.h"
#include "table/wal.h"

#define SIFT_TBL_META_FLAG		0x00020000	/* SiftMetaPageData.flags: this relation is a sift_table */
#define SIFT_TBL_WBUF_MAGIC	0x444C5441	/* "DLTA" */
#define SIFT_TBL_MAX_OFF		MaxHeapTuplesPerPage
#define SIFT_TBL_MAX_WBUF_PAGES 1024
#define SIFT_TBL_VBLOCKS_SB		SIFT_SB_PAGES
#define SIFT_TBL_ROW_MAX_INLINE	(BLCKSZ / 2)	/* a row above this goes to overflow pages */

/* The next vblock to hand out: the field a table has no other use for */
#define SIFT_TBL_NEXT_VBLOCK(meta)	((meta)->sum_dl)

/* Write buffer header page: SiftWbufHeaderData (lane 0 is the page chain) then this */
typedef struct SiftTblWbufHdr
{
	uint32		magic;
	uint32		flags;			/* reserved (was a sealed flag: a sealed segment is told by the flags of its pages) */
	uint64		vbase;			/* first vblock; page i is vblock vbase + i */
	uint32		vcap;			/* vblocks reserved (>= the pages the segment may take) */
	uint32		npages;
	BlockNumber page[SIFT_TBL_MAX_WBUF_PAGES];
} SiftTblWbufHdr;

#define TBL_WBUF_HDR_USED	(MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTblWbufHdr))

/*
 * Write buffer data page: SiftTblPageHdr (next first: the store walks the chain to mark referenced blocks, flags at the offset of
 * SIFT_WBUFPAGE_SEALED), then records forward. slot[k] is the offset (from the page data start) of the record of TID offset k + 1, 0 = none.
 */
typedef struct SiftTblPageHdr
{
	BlockNumber next;
	uint16		nrows;			/* slots used */
	uint16		flags;
	uint32		vblock;
	BlockNumber ovf_next;		/* OVERFLOW pages: the next page of the row's bytes */
	uint16		slot[SIFT_TBL_MAX_OFF];
} SiftTblPageHdr;

#define SIFT_TBL_PAGE_SEALED	0x0001	/* = SIFT_WBUFPAGE_SEALED: set on every page when the segment is sealed (sift_lane_flag_sealed_pages) */
#define SIFT_TBL_PAGE_OVFDATA	0x0100	/* continuation bytes of an overflow row, no slots */
#define SIFT_TBL_PAGE_TAIL		0x0200	/* an OVFDATA page the write buffer's page table does not list (no vblock): the bytes of a row too wide for the table of its buffer */

#define TBL_PAGE(page)	((SiftTblPageHdr *) SiftPageGetData(page))
#define TBL_PAGE_INIT	MAXALIGN(sizeof(SiftTblPageHdr))

/* A row record; a MinimalTuple of len bytes follows (an overflow head: its first piece; see aux) */
typedef struct SiftTblRec
{
	uint32		len;			/* bytes of the row (MinimalTuple t_len) */
	TransactionId xmin;
	CommandId	cmin;
	uint16		flags;
	uint16		inline_len;		/* bytes of the row stored in this record (0 for an overflow row) */
	uint32		aux;			/* OVF: first overflow block */
	uint32		token;			/* SPEC: the speculative insertion token */
} SiftTblRec;

#define SIFT_TBL_REC_DEAD		0x0001	/* removed (killed speculative insertion, or VACUUM) */
#define SIFT_TBL_REC_SPEC		0x0002	/* speculative insertion in progress: token is set */
#define SIFT_TBL_REC_OVF		0x0004	/* the row continues in overflow pages */

StaticAssertDecl(sizeof(SiftTblPageHdr) + 16 < BLCKSZ / 4, "page header leaves room for rows");
StaticAssertDecl(TBL_WBUF_HDR_USED <= SIFT_PAGE_PAYLOAD, "write buffer header fits a page");

typedef struct SiftTblSeg
{
	uint64		gen;
	BlockNumber hdr;
	uint64		vbase;
	uint32		vcap;
	uint32		npages;			/* pages known */
	BlockNumber page[SIFT_TBL_MAX_WBUF_PAGES];
} SiftTblSeg;

typedef struct SiftTblRel
{
	Oid			relid;
	RelFileNumber relnumber;
	MemoryContext cxt;
	bool		initialized;	/* blocks exist and carry the table layout */
	bool		invalid;		/* relcache invalidation: replaced by the next sift_tbl_rel */
	SiftDirSnapshot *dir;		/* in cxt: sift_tbl_dir_load replaces it */
	int			nwbuf;
	SiftTblSeg *wbuf;			/* [nwbuf], directory order = ascending vbase */
	uint32		wbuf_version;	/* the directory version wbuf was built for (dir.version is also set by the readers of the directory that do not rebuild it) */
	SiftTombLog tomb;			/* the log of deleted, updated and locked versions (core/f1/tomb/tomb.h) */
	/* the settled prefixes of HOT chains (sift_tbl_chain_skip): a member -> the first one after it not ended by an update every snapshot sees, for the log of generation hops_gen */
	struct HTAB *hops;
	uint64		hops_gen;
	/* the page this backend appends to */
	uint64		tgt_gen;
	BlockNumber tgt_blk;
	Size		tgt_room;
	/* column groups (table/f1/seg.c) */
	struct SiftTblLayout *layout;
	struct SiftTblGroupCache *gcache;
	bool		fresh;			/* the new table of a rewrite: nobody else reads it, its released extents are reusable at once */
	/* what this backend saw when it last asked for the background pass (auto_defrag_check), and when it last looked (sift_tbl_auto_defrag_tick) */
	uint64		defrag_tombs;
	uint64		defrag_scans;	/* the reads of the table then (the scan count of the metapage) */
	int64		defrag_free;
	int64		defrag_at;
	uint64		defrag_vblock;	/* the next virtual block then: a write buffer opened since is a writer that reuses the free blocks */
	TransactionId settle_horizon;	/* the oldest xmin when this backend last asked for the settling of closed write buffers: they wait for it to move */
	struct SiftTblOpts *opts;	/* the options set on this table (sift.table_set_option), read with the cache entry */
} SiftTblRel;

/*
 * What a scan judges the pages of its directory with: its own copies, taken when it opened, so that another scan of the backend that refreshes the cache entry
 * (SiftTblRel) or an invalidation that replaces it changes nothing under it. st gives the tombstone log, which only grows while a scan may read it
 * (SiftTombLog.keep).
 */
typedef struct SiftTblScanState
{
	SiftTblRel *st;
	SiftTblSeg *wbuf;			/* [nwbuf] the write buffers of the scan's directory */
	int			nwbuf;
	struct SiftTblVers *vers;	/* the groups with unfrozen rows of the same directory */
	Snapshot	snapshot;
} SiftTblScanState;

/* The cache of rel (created on first use); ReadBuffer-level state is not held */
extern SiftTblRel *sift_tbl_rel(Relation rel);
extern void sift_tbl_rel_invalidate(Relation rel);
/* Re-reads the directory unless its version is the cached one (_full: always); write buffer page tables are extended lazily by sift_tbl_wbuf_page */
extern void sift_tbl_refresh(Relation rel, SiftTblRel *st);
extern void sift_tbl_refresh_full(Relation rel, SiftTblRel *st);
/* Lays the relation out when it is empty (idempotent, any backend); a writer calls it before its first access */
extern uint64 sift_tbl_nvblocks(Relation rel);

/* A row version found in storage */
typedef struct SiftTblRowVer
{
	SiftKey		key;
	bool		wbuf;			/* write buffer row: xmin/cmin/flags valid, else a column group row (frozen unless segxmin) */
	TransactionId xmin;
	CommandId	cmin;
	uint16		flags;
	uint32		token;			/* SPEC: the speculative insertion token */
	HeapTuple	tuple;			/* the row, palloc'd (HeapTuple format, t_self set) */
} SiftTblRowVer;

/*
 * Column groups with rows that are not final (docs/COL-TAM.md section 7). A write buffer promoted while its rows are not final becomes a
 * group whose units keep the xmin and cmin of every row (the engine's version section, col/f1/ver.h); a frozen row has xmin 0, and the
 * directory entry says SIFT_SEG_VERS while some row is not. The visibility of a row is sift_tbl_visible's, as for a write buffer record; a
 * group whose rows are all final loses the flag (VACUUM, a merge of its rows) and its vectors with the next rewrite. A group of 3.0.1 carried
 * one xid and one command for all its rows; the engine reads that as constant vectors, so there is one case here.
 */
typedef struct SiftTblVers SiftTblVers;

/* What a snapshot makes of the insertions of the rows of a unit */
typedef enum SiftTblVerState
{
	SIFT_TBL_VER_ALL,			/* every row was inserted before the snapshot (or the unit has no unfrozen row): only the tombstones decide */
	SIFT_TBL_VER_NONE,			/* none was: the unit has no visible row */
	SIFT_TBL_VER_ROWS			/* decide row by row */
} SiftTblVerState;

/* The versions of the rows of one page of a unit, for sift_tbl_vers_rowver; xmin NULL: the page's rows are frozen */
typedef struct SiftTblVerPage
{
	const uint32 *xmin;
	const uint32 *cmin;
	uint32		first;
	uint64		offmask[SIFT_OFFMASK_WORDS];
} SiftTblVerPage;

static inline bool
sift_tbl_seg_unfrozen(const SiftSegEntry *e)
{
	/* 3.0.1 wrote the xid of the one command that wrote the whole group in reserved (format 1.3); 3.1 sets SIFT_SEG_VERS */
	return e->kind == SIFT_SEG_IMMUTABLE && ((e->flags & SIFT_SEG_VERS) || (e->format < SIFT_COL_FORMAT_VERS && e->reserved != 0));
}

/* The groups with unfrozen rows of a directory copy (the copy must stay protected by a snapshot of the caller) */
extern SiftTblVers *sift_tbl_vers_build(Relation rel, SiftTblRel *st, const SiftDirSnapshot *dir, MemoryContext cxt);
/* What the snapshot makes of the unit of superblock sb, from its summary; a live writer's rows an MVCC snapshot does not see are a serializable conflict out */
extern SiftTblVerState sift_tbl_vers_sb(Relation rel, Snapshot snapshot, SiftTblVers *vers, uint32 sb);
/* The versions of the rows of page vblock when sift_tbl_vers_sb said ROWS */
extern void sift_tbl_vers_page(SiftTblVers *vers, BlockNumber vblock, SiftTblVerPage *vp);
/* The insertion of the row at offset off of the page: xmin and cmin (0, 0 when frozen or not a row of the unit) */
extern void sift_tbl_vers_rowver(const SiftTblVerPage *vp, uint32 off, TransactionId *xmin, CommandId *cmin);
/* The same decision for the summary of one unit (what a scan holds) */
extern SiftTblVerState sift_tbl_ver_state(Relation rel, Snapshot snapshot, const SiftColVerSum *sum);

/* The record of TID offset off in a write buffer page (locked or a copy); NULL when there is none */
extern const SiftTblRec *sift_tbl_page_rec(Page page, uint64 gen, uint32 off);
/* The bytes of an overflow row that a continuation page of write buffer gen holds; a page that is none, or holds no bytes, is corruption */
extern uint32 sift_tbl_ovf_piece(Page page, uint64 gen);
/* The row of a record as a HeapTuple (an overflow row is read from its pages); t_self/t_tableOid are the caller's */
extern BlockNumber sift_tbl_wbuf_page(Relation rel, SiftTblSeg *seg, uint32 idx);
extern void sift_tbl_seg_load(Relation rel, SiftTblSeg *seg);
extern bool sift_tbl_load_vblock_in(Relation rel, SiftTblSeg *segs, int nsegs, BlockNumber vblock, Page copy, uint64 *gen, bool *held);
/* Clears the bits of offmask (bit i: offset i + 1, SIFT_OFFMASK_WORDS words of 64) whose row is not visible to snapshot; returns the bits left */
/* The log of the table's HOT chains as this backend has read it, NULL when it holds none */
extern const SiftTombLog *sift_tbl_chains(Relation rel);
extern int	sift_tbl_filter_page(IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask);
extern void sift_tbl_f1_check(struct SiftCheck *ck, Relation rel);
/* The same for a reader that has its own copy of the directory: vers are the unfrozen groups of that copy */
extern int	sift_tbl_filter_page_vers(Relation rel, const SiftTblScanState *ss, BlockNumber vblock, uint64 *offmask, bool chain);

/* Sets flag bits of the record of tid (killed speculative insertion) */
extern void sift_tbl_rec_flag(Relation rel, SiftTblRel *st, ItemPointer tid, uint16 set, uint16 clear);
/* A write buffer page, exclusively locked, for VACUUM: the caller edits records through a GenericXLog copy */
extern Buffer sift_tbl_lock_page(Relation rel, const SiftTblSeg *seg, uint32 idx);

extern bool sift_tbl_visible(Relation rel, const SiftTblRel *st, Snapshot snapshot, const SiftTblRowVer *rv);
extern bool sift_tbl_deleted_by_self(const SiftTblRel *st, Snapshot snapshot, uint64 key);
/* The insertion of the version is visible; *dead set when no snapshot will ever see it */
extern bool sift_tbl_inserted_visible(Snapshot snapshot, const SiftTblRowVer *rv, bool *dead);

typedef enum SiftTblDelState
{
	SIFT_TBL_DEL_NONE,			/* not deleted by anyone (locks aside) */
	SIFT_TBL_DEL_SELF,			/* deleted or updated by the current transaction */
	SIFT_TBL_DEL_INPROGRESS,	/* another transaction is deleting or updating it */
	SIFT_TBL_DEL_DELETED,		/* committed delete */
	SIFT_TBL_DEL_UPDATED		/* committed update: succ is the newer version */
} SiftTblDelState;

typedef struct SiftTblDel
{
	SiftTblDelState state;
	TransactionId xid;			/* the deleter (state != NONE) */
	CommandId	cid;
	uint64		succ;
	bool		hot;			/* the update is a HOT one: the new version is the next of the chain of this one */
	TransactionId lockxid;		/* an in-progress locker (another transaction), InvalidTransactionId if none */
	bool		self_locked;	/* the current transaction holds a lock entry */
} SiftTblDel;

/* The version the HOT update of key (the last one the log tells of, aborted ones left out) led to: false when it has none */
extern bool sift_tbl_hot_next(const SiftTblRel *st, uint64 key, uint64 *succ);
/* The deletion state of key by the log as it is now (no snapshot: the writers' view) */
extern void sift_tbl_del_state(const SiftTblRel *st, uint64 key, SiftTblDel *del);
/* The inserter of tid and the deleter of the last version a HOT update reached. xmax is invalid when that version is still live. false: tid is not stored */
extern bool sift_tbl_f1_chain_end(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
/*
 * The first member of the HOT chain from key (key itself included) that no HOT update the snapshot sees ended: the members before it are not visible to the snapshot whatever
 * their rows say, and no row of theirs is read. *dead (when not NULL): cleared unless every member passed is dead for every snapshot
 */
extern uint64 sift_tbl_chain_skip(Relation rel, SiftTblRel *st, Snapshot snapshot, uint64 key, bool *dead);

extern TableScanDesc sift_tbl_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key,
										 ParallelTableScanDesc pscan, uint32 flags);
extern void sift_tbl_scan_end(TableScanDesc scan);
extern void sift_tbl_scan_rescan(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat,
								 bool allow_sync, bool allow_pagemode);
extern bool sift_tbl_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot);
/* The next stored row version of a scan, visible to its snapshot or not (VACUUM FULL): rv->tuple is palloc'd, rv->xmin unset for a row of a column group */
extern void sift_tbl_scan_set_tidrange(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid);
extern Size sift_tbl_parallelscan_estimate(Relation rel);
extern Size sift_tbl_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_parallelscan_reinitialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_index_fetch_reset(IndexFetchTableData *data);
extern void sift_tbl_index_fetch_end(IndexFetchTableData *data);
extern bool sift_tbl_index_fetch_tuple(IndexFetchTableData *scan, ItemPointer tid, Snapshot snapshot,
									   TupleTableSlot *slot, bool *call_again, bool *all_dead);
extern bool sift_tbl_tuple_fetch_row_version(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot);
extern bool sift_tbl_tuple_tid_valid(TableScanDesc scan, ItemPointer tid);
extern void sift_tbl_tuple_get_latest_tid(TableScanDesc scan, ItemPointer tid);
extern bool sift_tbl_tuple_satisfies_snapshot(Relation rel, TupleTableSlot *slot, Snapshot snapshot);
extern TransactionId sift_tbl_index_delete_tuples(Relation rel, TM_IndexDeleteOp *delstate);
#if PG_VERSION_NUM >= 180000
extern bool sift_tbl_scan_bitmap_next_tuple(TableScanDesc scan, TupleTableSlot *slot, bool *recheck,
											uint64 *lossy_pages, uint64 *exact_pages);
#endif
extern bool sift_tbl_scan_analyze_next_block(TableScanDesc scan, ReadStream *stream);
extern double sift_tbl_index_build_range_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info,
											  bool allow_sync, bool anyvisible, bool progress, BlockNumber start_blockno,
											  BlockNumber numblocks, IndexBuildCallback callback, void *callback_state,
											  TableScanDesc scan);
extern void sift_tbl_index_validate_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info,
										 Snapshot snapshot, struct ValidateIndexState *state);
extern void sift_tbl_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy);
extern bool sift_tbl_scan_sample_next_block(TableScanDesc scan, struct SampleScanState *scanstate);
extern bool sift_tbl_scan_sample_next_tuple(TableScanDesc scan, struct SampleScanState *scanstate,
											TupleTableSlot *slot);

typedef struct SiftTblLayout SiftTblLayout;
typedef struct SiftTblGroupScan SiftTblGroupScan;

/* ERROR when the table has more columns than a column segment holds (called at CREATE TABLE) */
extern void sift_tbl_f1_paths_check(Relation rel, AttrNumber attno, const char *spec);
/* No snapshot sees xid as running (a frozen xid, that of a chain's root the log keeps, always) */
extern bool sift_tbl_xid_removable(Relation rel, TransactionId xid);

/*
 * The slot of a sift_table (table/f1/slot.c): a virtual slot that decodes the attributes of a row of a column group on demand.
 * store_group: the row at position pos of the vectors of the current unit of g (token), tid its TID; store_tuple: a row as a HeapTuple
 * that stays valid until the slot is cleared (t_self and t_tableOid are the row's TID and table).
 */
extern void sift_tbl_slot_init(void);
extern const TupleTableSlotOps *sift_tbl_slot_ops(void);
extern const size_t *sift_f1_pg_off(void);

/* Makes the unit of the live row tid the current one of the table's fetch scan: *token and *pos are what sift_tbl_slot_store_group takes */
extern bool sift_tbl_gscan_next(SiftTblGroupScan *g, SiftTblRowVer *rv);
/* Backward: the row before the one last returned, in the order sift_tbl_gscan_next goes; seek_end first starts from the last row */
extern bool sift_tbl_gscan_prev(SiftTblGroupScan *g, SiftTblRowVer *rv);
extern void sift_tbl_gscan_seek_end(SiftTblGroupScan *g);
/* A live row of a block of the groups left undecoded: where its unit holds it (a slot reads its columns by token and pos, sift_tbl_slot_store_group), and its version */
typedef struct SiftTblBlockRow
{
	ItemPointerData tid;
	uint32		token;
	uint32		pos;
	TransactionId xmin;			/* 0: frozen */
	CommandId	cmin;
} SiftTblBlockRow;

/*
 * Promotes the write buffers that stopped taking rows and whose rows are all final (decided, and older than oldest) into column
 * segments; returns the number promoted. vacuum: rows flagged DEAD by this VACUUM are dropped, otherwise a segment with one waits for it.
 * While the directory is more than half full a write buffer is promoted whatever its rows are (any mix of writers, commands and
 * subtransactions, none speculative): the rows that are not final keep their xmin and cmin in the group. Takes the maintenance lock (not
 * waiting unless vacuum).
 */
extern int	sift_tbl_promote(Relation rel, SiftTblRel *st, TransactionId oldest, bool vacuum);
/* A writer closed a write buffer: promotes, freezes the groups whose rows are final and merges (steps at most) while the directory is more
 * than half full; returns the write buffers promoted. A close takes SIFT_TBL_SETTLE_STEPS, a writer held back by sift.table_backpressure
 * SIFT_TBL_ROOM_STEPS. */
extern int	sift_tbl_settle(Relation rel, SiftTblRel *st, TransactionId oldest, bool wait, int steps);
#define SIFT_TBL_SETTLE_STEPS	4
#define SIFT_TBL_ROOM_STEPS		16
/* VACUUM: the column segments with dead rows get the pre-aggregates net of them (table/f1/net.c) */
extern void sift_tbl_net_refresh(Relation rel, SiftTblRel *st);

/* Keys (blk << 16 | off), runs of consecutive rows of a unit: nothing else of the table lies between the ends of one */
typedef struct SiftTblKeyRuns
{
	MemoryContext mcxt;			/* of the array */
	int			n;
	int			cap;
	SiftKey	   (*run)[2];
} SiftTblKeyRuns;

/* Where sift_tbl_aborted_runs stopped: the group and the unit it goes on at */
typedef struct SiftTblAbortScan
{
	int			seg;
	uint32		unit;
} SiftTblAbortScan;

extern PGDLLIMPORT int sift_tbl_max_segments;
extern PGDLLIMPORT int sift_tbl_vblock_floor;
extern PGDLLIMPORT int sift_tbl_init_gate;

/* The names of the per-table options of Format 1, as sift.table_option_names() answers for it */
extern Datum sift_tbl_f1_option_names(void);
extern char *sift_tbl_f1_option_default(const char *name, const char **setting);
extern PGDLLIMPORT int sift_tbl_seal_gate;
#ifdef SIFT_TESTING
/* Test only: waits for the advisory lock of this number to be free (0 = no gate), so that a test holds a window open */
#define sift_tbl_gate(number)	sift_test_hold(number)
#else
#define sift_tbl_gate(number)	((void) 0)
#endif
extern PGDLLIMPORT char *sift_tbl_compression_spec;

/*
 * sift.table_bulk_groups: the rows of a load are encoded into column groups instead of write buffer pages (table/f1/load/load.c). wanted: does the load
 * of rel qualify (decided once per load, and kept until it ends); row: encodes mtup under the next TID of the load, which it returns in tid;
 * finish: writes the rows that wait (the end of the command; the end of the transaction is the last chance). frozen: rows with no writer.
 */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_load_publish;
extern PGDLLIMPORT bool sift_test_load_reap_late;
extern PGDLLIMPORT int sift_test_load_unit_bytes;
extern PGDLLIMPORT int sift_test_load_segment_kb;
extern PGDLLIMPORT int sift_test_vacuum_batch_bytes;
extern PGDLLIMPORT bool sift_test_bitmap_no_visible;
extern PGDLLIMPORT int sift_test_bitmap_bulk_rows;
#endif

/*
 * The per-table options (table/f1/options.c, docs/COL-TAM.md section 8): the sift.table_* settings that one table can override with sift.table_set_option. The
 * rows live in sift.table_option_values and are read with the cache entry of the table (sift_tbl_rel), so a use is a bit test and an array read; the setting
 * answers where the table sets nothing. Every id is the setting of the same name without the prefix.
 */
#define SIFT_TBL_WBUF_MIN_KB 2048

typedef enum SiftTblOptId
{
	SIFT_TBLOPT_WRITE_BUFFER_LIMIT,
	SIFT_TBLOPT_WIDE_ROWS,
	SIFT_TBLOPT_INLINE_PROMOTE,
	SIFT_TBLOPT_ASYNC_PROMOTE,
	SIFT_TBLOPT_BACKPRESSURE,
	SIFT_TBLOPT_HOT_UPDATE,
	SIFT_TBLOPT_BULK_GROUPS,
	SIFT_TBLOPT_DICT_LOOKUP,
	SIFT_TBLOPT_KEY_TABLE,
	SIFT_TBLOPT_COMPRESSION,
	SIFT_TBLOPT_DEAD_REWRITE_PCT,
	SIFT_TBLOPT_AUTO_DEFRAG,
	SIFT_TBLOPT_AUTO_DEFRAG_FREE_PCT,
	SIFT_TBLOPT_AUTO_DEFRAG_BUDGET,
	SIFT_TBLOPT_AUTO_DEFRAG_COALESCE,
	SIFT_TBLOPT_AUTO_DEFRAG_INDEXES,
	SIFT_TBLOPT_KEY_ORDER,
	SIFT_TBLOPT_N
} SiftTblOptId;

#define SIFT_TBL_KEY_MAX	8		/* columns of a key_order */

/* The canonical text of a key_order for the table (names as it has them, quoted where needed); ERROR for a column it lacks, a repeated one, a type with no btree order */
extern char *sift_tbl_key_order_check(Relation rel, const char *spec);

/* How far the rows of the table are from its key_order, read from the zones of the first key column of every unit (no chunk is read) */
typedef struct SiftTblKeyState
{
	bool		known;			/* the first key column has zones: an integer, date or timestamp column */
	int64		rows;			/* live rows of the column groups */
	int64		units;
	double		units_per_key;	/* units an equality on the first key column reads on average: 1 for a sorted table, units for a scattered one */
	double		out_of_order_pct;	/* 100 * (units_per_key - 1) / (units - 1) */
} SiftTblKeyState;
#define SIFT_TBL_KEY_DECAY_PCT	5		/* the out-of-order share of the units from which VACUUM says the key_order has drifted */
/* NOTICE: the key_order just set, the table's present order and what the rewrite that sorts it writes; and the one VACUUM raises when the order has drifted */
extern void sift_tbl_key_order_notice(Relation rel, const char *spec);

extern bool sift_tbl_opt_bool(const SiftTblRel *st, SiftTblOptId id);
extern int	sift_tbl_opt_int(const SiftTblRel *st, SiftTblOptId id);
extern const char *sift_tbl_opt_str(const SiftTblRel *st, SiftTblOptId id);
/* Reads the options of the table into its new cache entry (from sift_tbl_rel) */
extern void sift_tbl_opts_load(SiftTblRel *st);

/* The callbacks of the table access method, behind the dispatch of table/am.c (table/f1/ops.c) */
extern const TableAmRoutine sift_tbl_f1_methods;

/*
 * The new table of a rewrite written as column segments directly: the rows get dense TIDs in the order they are added; finish
 * publishes the segments in one directory change. The table is private to the rewrite.
 */
typedef struct SiftTblBulk SiftTblBulk;
/* Does the rewrite keep the stored version rv (rv->tuple unset)? */
typedef bool (*SiftTblKeep) (const SiftTblRowVer *rv, void *arg);

/* The default of sift.table_dead_rewrite_pct: segments kept up to a third dead hold the file near 1.4 times its live size */
#define SIFT_TBL_LOOKUP_PCT	25		/* the stored orders of the dictionaries of a segment take at most this percent of its chunks */
#define SIFT_TBL_DEAD_PCT	30

/*
 * Space maintenance without VACUUM (table/f1/vacuum/vacuum.c, docs/COL-TAM.md section 7): sift_tbl_maintain is VACUUM's work on the column segments
 * and the file minus what needs the indexes (their cleanup, and so the tombstone rewrite). The background pass is requested by the backend
 * that closes a write buffer, deletes or reads when sift_tbl_auto_defrag_tick finds the table worth it.
 */
typedef struct SiftTblMaintain
{
	bool		busy;			/* another VACUUM or pass has the table: nothing was done */
	int64		dead_rows;		/* liveness bits cleared */
	int			promoted;
	int			merged;
	BlockNumber blocks_before;
	BlockNumber blocks_after;
} SiftTblMaintain;

/* The caller holds ShareUpdateExclusiveLock on rel. background: a worker (throttled, short exclusive window); clear: also clears the dead rows */
extern void sift_tbl_maintain(Relation rel, bool background, bool clear, SiftTblMaintain *r);
/* Asks for the pass when the table is worth it; at most once per sift.maintenance_naptime of a backend. Called where rows are deleted and read as well as where a write buffer closes: a table of small writes may close none */
extern void sift_tbl_maint_worker_main(Datum main_arg);
extern void sift_tbl_settle_worker_main(Datum main_arg);

#endif							/* SIFT_TABLE_H */
