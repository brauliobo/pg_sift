#ifndef SIFT_TABLE_F2_FFI_H
#define SIFT_TABLE_F2_FFI_H
#include "postgres.h"
#include "lib/stringinfo.h"
#include "utils/rel.h"
#include "col/f2/gbuf/gbuf.h"
#include "table/f2/access.h"
#include "storage/itemptr.h"
#include "core/runtime.h"
#include "col/f2/tid/hash.h"
#include "col/f2/f2.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/store/ops.h"
#include "access/xlogreader.h"
#include "storage/bufpage.h"
#include "core/bounds.h"
#include "storage/buf.h"
#include "core/f2/meta.h"
extern void sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid));
extern uint64 sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const struct SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);
typedef struct SiftColDeltaScan SiftColDeltaScan;
extern const struct SiftPlanSnapshot *sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const struct SiftPlanSnapshot *view);
extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);
extern bool sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
												 uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain);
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
extern void sift_cddir_page_widen_last(Page page, const SiftColDeltaBatch *b);
extern void sift_cddir_page_init(Page page, uint64 gen, uint32 part_id, BlockNumber next_dir_blk, uint32 pages_before);
extern void sift_cddir_page_append_batch(Page page, const SiftColDeltaDirEntry *ents, int n, uint32 expect_prev_total, FullTransactionId min_xid, FullTransactionId max_xid);
extern const char *sift_cddir_page_check(const char *page);
extern const char *sift_cddir_page_span(const char *page, int npages, bool newest, int *lo, int *hi);
extern const char *sift_cddir_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out);
/* Every directory entry of the chain, oldest first, with the directory blocks read */
extern const char *sift_cddir_chain_entries(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir);
typedef struct SiftColDeltaDiskReader
{
	Relation	rel;
	uint32		part_id;
	uint64		snap_manifest_ver;
	uint32	   *head_mask;
} SiftColDeltaDiskReader;
extern uint32 sift_col_delta_head_mask(SiftColDeltaDiskReader *d, const SiftPartTailView *tv);
extern SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d);
/* The directory pages on disk (generic WAL, the partition lock held) */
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
#include "col/f2/meta.h"
#include "core/f2/manifest/ffi.h"
#include "access/genam.h"
#include "access/transam.h"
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
/* A block of the part, decompressed: one allocation in the current memory context, `len` bytes of rows behind its columns */
typedef struct SiftRowPackBlk
{
	uint32		nrows;
	uint32		len;
	uint16		ncols;
	uint16		pad;
} SiftRowPackBlk;
extern SiftRowPackBlk *sift_row_pack_read_block(Relation rel, const SiftPart *part, uint32 blk);
extern void sift_tbl_f2_cost_hook_init(void);
typedef struct SiftVacOrphanBatch
{
	uint64		limit;
	void	   *rs;
	bool		deferred;
} SiftVacOrphanBatch;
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
extern void sift_tbl_f2_scan_set_prune(TableScanDesc scan, const SiftTblF2Prune *prune);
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
	/* ParallelTableScanDescData is 16 bytes on PG 17 vs 24 on PG 18+; pad so lock/tail match CSiftTblF2Parallel. */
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
extern TransactionId sift_vm_horizon_xid(FullTransactionId fx, FullTransactionId next);
typedef struct SiftVmOrphanPrep SiftVmOrphanPrep;
extern bool sift_tbl_vm_orphan_prep_reaped(ItemPointer itemptr, const SiftVmOrphanPrep *prep);
extern void sift_tbl_vm_orphan_dropping(Oid relid);
#endif	/* SIFT_TABLE_F2_FFI_H */
