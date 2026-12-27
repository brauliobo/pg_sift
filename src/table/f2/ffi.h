#ifndef SIFT_TABLE_F2_FFI_H
#define SIFT_TABLE_F2_FFI_H

#include "postgres.h"
#include "table/ffi.h"
#include "storage/itemptr.h"
#include "core/u64set.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/tid/hash.h"
#include "table/f2/row/pack.h"
#include "col/f2/f2.h"
#include "table/f2/tbl.h"
#include "table/f2/col_delta/ffi.h"
#include "executor/tuptable.h"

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

#endif
