#ifndef SIFT_TABLE_F1_FFI_H
#define SIFT_TABLE_F1_FFI_H
#include "core/host.h"
#include "access/tableam.h"
#include "storage/read_stream.h"
#include "utils/snapshot.h"
#include "col/f1/enc/enc.h"
#include "col/f1/seg/seg.h"
#include "core/f1/store/store.h"
#include "core/f1/tomb/tomb.h"
#include "core/visibility/visibility.h"
#include "table/ffi.h"
#include "postgres.h"
#include "storage/lockdefs.h"
#include "utils/relcache.h"
#include "col/f1/ffi.h"
#define SIFT_TBL_MAX_OFF		MaxHeapTuplesPerPage
#define SIFT_TBL_MAX_WBUF_PAGES 1024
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
#define TBL_PAGE(page)	((SiftTblPageHdr *) SiftPageGetData(page))
#define TBL_PAGE_INIT	MAXALIGN(sizeof(SiftTblPageHdr))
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
	struct HTAB *hops;
	uint64		hops_gen;
	uint64		tgt_gen;
	BlockNumber tgt_blk;
	Size		tgt_room;
	struct SiftTblLayout *layout;
	struct SiftTblGroupCache *gcache;
	bool		fresh;			/* the new table of a rewrite: nobody else reads it, its released extents are reusable at once */
	uint64		defrag_tombs;
	uint64		defrag_scans;	/* the reads of the table then (the scan count of the metapage) */
	int64		defrag_free;
	int64		defrag_at;
	uint64		defrag_vblock;	/* the next virtual block then: a write buffer opened since is a writer that reuses the free blocks */
	TransactionId settle_horizon;	/* the oldest xmin when this backend last asked for the settling of closed write buffers: they wait for it to move */
	struct SiftTblOpts *opts;	/* the options set on this table (sift.table_set_option), read with the cache entry */
} SiftTblRel;
extern void sift_tbl_refresh(Relation rel, SiftTblRel *st);
extern void sift_tbl_refresh_full(Relation rel, SiftTblRel *st);
extern uint64 sift_tbl_nvblocks(Relation rel);
/* The record of TID offset off in a write buffer page (locked or a copy); NULL when there is none */
extern const SiftTblRec *sift_tbl_page_rec(Page page, uint64 gen, uint32 off);
extern BlockNumber sift_tbl_wbuf_page(Relation rel, SiftTblSeg *seg, uint32 idx);
extern bool sift_tbl_load_vblock_in(Relation rel, SiftTblSeg *segs, int nsegs, BlockNumber vblock, Page copy, uint64 *gen, bool *held);
extern const SiftTombLog *sift_tbl_chains(Relation rel);
extern int	sift_tbl_filter_page(IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask);
extern void sift_tbl_f1_check(struct SiftCheck *ck, Relation rel);
/* A write buffer page, exclusively locked, for VACUUM: the caller edits records through a GenericXLog copy */
extern Buffer sift_tbl_lock_page(Relation rel, const SiftTblSeg *seg, uint32 idx);
extern bool sift_tbl_f1_chain_end(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
extern TableScanDesc sift_tbl_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key,
										 ParallelTableScanDesc pscan, uint32 flags);
extern void sift_tbl_scan_end(TableScanDesc scan);
extern void sift_tbl_scan_rescan(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat,
								 bool allow_sync, bool allow_pagemode);
extern bool sift_tbl_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot);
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
extern void sift_tbl_f1_paths_check(Relation rel, AttrNumber attno, const char *spec);
extern void sift_tbl_slot_init(void);
extern const TupleTableSlotOps *sift_tbl_slot_ops(void);
extern const size_t *sift_f1_pg_off(void);
extern void sift_tbl_net_refresh(Relation rel, SiftTblRel *st);
extern PGDLLIMPORT int sift_tbl_max_segments;
extern PGDLLIMPORT int sift_tbl_vblock_floor;
extern PGDLLIMPORT int sift_tbl_init_gate;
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
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_load_publish;
extern PGDLLIMPORT bool sift_test_load_reap_late;
extern PGDLLIMPORT int sift_test_load_unit_bytes;
extern PGDLLIMPORT int sift_test_load_segment_kb;
extern PGDLLIMPORT int sift_test_vacuum_batch_bytes;
extern PGDLLIMPORT bool sift_test_bitmap_no_visible;
extern PGDLLIMPORT int sift_test_bitmap_bulk_rows;
#endif
#define SIFT_TBL_KEY_MAX	8		/* columns of a key_order */
extern const TableAmRoutine sift_tbl_f1_methods;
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
extern void sift_tbl_f1_cost_init(void);
extern bool sift_f1_tbl_owns(Oid relid);
/* The relation of a source (the index, or the table) and the heap its rows belong to (the table itself for a sift_table); AccessShareLock held until sift_f1_rel_close */
typedef struct SiftF1Rel
{
	Relation	rel;
	Relation	heap;
} SiftF1Rel;
extern SiftF1Rel sift_f1_rel_open(Oid relid, bool is_table);
extern void sift_f1_rel_close(const SiftF1Rel *r);
extern SiftSrcLayout *sift_f1_tbl_layout(Relation rel);
extern void sift_f1_tbl_stats(Relation rel, SiftSrcStats *st);
extern void sift_f1_tbl_preagg(Relation rel, SiftSrcPreagg *pa);
extern void sift_f1_tbl_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
extern bool sift_f1_tbl_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
extern bool sift_f1_tbl_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);
typedef struct SiftTblScanSeg {
	uint64 gen;
	uint64 vbase;
	BlockNumber hdr;
	uint16 vcap;
	uint16 npages;
} SiftTblScanSeg;
StaticAssertDecl(SIFT_TBL_MAX_WBUF_PAGES <= PG_UINT16_MAX, "snapshot page counts fit");
StaticAssertDecl(SIFT_DIR_POLICY_MAX * sizeof(SiftTblScanSeg) + sizeof(SiftTblSeg) <= 32 * 1024,
				 "write buffer snapshot and current page map fit the scan window");
typedef struct SiftTblCursor {
	int index;
	uint32 first;
	bool forward;
	uint64 requests;
	uint64 comparisons;
	uint64 transitions;
	uint64 reversals;
} SiftTblCursor;
StaticAssertDecl(sizeof(SiftTblCursor) <= 128, "write buffer cursor fits");
typedef struct SiftTblParallel {
	ParallelTableScanDescData base;
	pg_atomic_uint64 next;
	uint64 nunits;
	uint64 nwbuf;
	int nsegs;
	Size dir_len;
	char data[FLEXIBLE_ARRAY_MEMBER];
} SiftTblParallel;
typedef struct F1ScanRsBox {
	MemoryContextCallback cb;
	void *rs;
} F1ScanRsBox;
typedef struct SiftTblScan {
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	SiftTblRel *st;
	void *rs;
	F1ScanRsBox *rs_box;
	MemoryContext rowcxt;
	TupleDesc desc;
	bool snap_registered;
	int nseg;
	const SiftTblScanSeg *seg;
	SiftTblCursor cursor;
	SiftTblSeg map;
	uint32 ndpages;
	const SiftTblScanSeg *cur;
	BlockNumber curv;
	Page copy;
	uint32 nrows;
	const SiftTblRec *rec;
	const SiftDirSnapshot *dir;
	SiftTblGroupScan *g;
	Bitmapset *want;
	SiftTblParallel *par;
	uint64 an_p, an_m, an_v;
	uint64 *an_ranges;
	int an_nranges;
	uint32 an_keep;
	uint64 an_mask[(SIFT_TBL_MAX_OFF + 63) / 64];
} SiftTblScan;
#endif	/* SIFT_TABLE_F1_FFI_H */
