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
#include "table/f2/col_delta/ffi.h"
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

/* How a column of the part is stored: kind a SiftCellKind; width the bytes of an integer (1, 2, 4 or 8); base what an integer's stored distance is from */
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

/* Called from sift_tbl_v2_init: the cost of the paths of a sift_table of Format 2.0 */
extern void sift_tbl_f2_cost_hook_init(void);

typedef struct SiftVacOrphanBatch
{
	uint64		limit;
	void	   *rs;
	bool		deferred;
} SiftVacOrphanBatch;

extern bool sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *batch, ItemPointer itemptr);

/* Offers the rows that the address hash of a part with a row pack names for the address (the hits) to hit, part by part, until it returns true; true when it did. No granule is read, no slab is flushed and the stage of the transaction is not written: an address the stage holds is not offered */
typedef bool (*SiftF2PackedHit) (SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg);
typedef struct SiftF2PackedTry
{
	SiftF2PackedHit hit;
	void	   *arg;
	uint64		manifest_ver;
	bool		found;
} SiftF2PackedTry;

/* Keep each small overlapping part in the same chunk as its oldest host (chosen is age-ascending). */
extern void sift_vac_order_chunks(const SiftPartDesc **chosen, int n, bool *attached);

typedef struct SiftScanWork
{
	uint64		windows, claims, skipped, reads, rewinds, rescans;
	uint32		parts, units;
	uint64		directory_pages, source_pages;
	Size		peak;
} SiftScanWork;

typedef struct SiftTblF2Prune SiftTblF2Prune;

/* The scan leaves out the granules whose zones say no row passes the predicates */
extern void sift_tbl_f2_scan_set_prune(TableScanDesc scan, const SiftTblF2Prune *prune);

extern const TupleTableSlotOps *sift_f2_slot_ops(void);

/* Attribute attnum of the row alone, without the attributes before it: the others are decoded when a read of the leading attributes reaches them (PostgreSQL's callbacks ask for a number of leading ones) */
extern Datum sift_f2_slot_getattr_single(TupleTableSlot *slot, int attnum, bool *isnull);
extern Datum sift_f2_slot_patch_datum(const SiftF2Store *store, Form_pg_attribute att, SiftCellKind kind, uint8 scale, const SiftColDeltaPatch *p, MemoryContext cx);
/* Restrict lazy getsomeattrs decoding on a SiftF2Slot to the attributes in want (1-based attnos). */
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

/*
 * The leases of a backend are idle between its transactions (the registry may take them away). The first row of a transaction into a table calls wake, which takes the lease back, or, where it was taken
 * away, drops the run of the pool of the table: the rows of a transaction never go to a run that no lease protects. A call costs a count while no lease of the backend is idle.
 */
struct SiftF2Store;

/* The 32 bits of the transaction of fx that a record of the map names as the newest one its bits hide from no snapshot; InvalidTransactionId where no snapshot can still need it to be waited for */
extern TransactionId sift_vm_horizon_xid(FullTransactionId fx, FullTransactionId next);

typedef struct SiftVmOrphanPrep SiftVmOrphanPrep;

extern bool sift_tbl_vm_orphan_prep_reaped(ItemPointer itemptr, const SiftVmOrphanPrep *prep);

/* The table is dropped: one this transaction wrote takes an orphan, for a rollback of a prepared drop keeps it without the rows it staged */
extern void sift_tbl_vm_orphan_dropping(Oid relid);

#endif	/* SIFT_TABLE_F2_FFI_H */
