/*
 * table/f2/vm/vm.h - the visibility map of a sift_table: which virtual blocks an index-only scan may trust without asking the table.
 *
 * A vblock is all visible when no snapshot can need the table to tell it more about its rows: (V1) it is closed, no backend may still put a row in it (below the least lease of the table, and below
 * the vblocks reserved so far) and it is full, so that no address was taken and given up (an index entry for a row that was never written); (V2) no slab holds a row of it; (V3) every part with a row of it is sealed for its inserters and older than the oldest transaction; (V4) no deletion vector
 * or pending delete may still stand for a row of it whose address an index has (a vector settled and cleaned out of the indexes is fine); (V5) no column delta chain touches it. Rows go
 * to a vblock only once, so the bit is never made untrue by an insert, and a delete or an update clears it first (sift_tbl_vm_clear).
 *
 * VACUUM validates each range against the writers that could have staged changes to it before setting its bits.
 */
#ifndef SIFT_TBL_F2_VM_H
#define SIFT_TBL_F2_VM_H

#include "postgres.h"

#include "access/genam.h"
#include "access/transam.h"
#include "storage/bufmgr.h"
#include "utils/relcache.h"

/* Whether this server logs the map of the table: preloaded, and the table is not a temporary one */
extern bool sift_tbl_vm_active(Relation rel);

/*
 * The lease VACUUM reads covers the transaction's first virtual block through its last. Filling a block can leave indexed rows in the stage until commit.
 * open takes a slot or registers a writer without a slot, and set publishes the first block after reserving it.
 */
extern void sift_tbl_vm_lease_open(Relation rel);
extern void sift_tbl_vm_lease_set(Relation rel, uint64 lo);
extern void sift_tbl_vm_lease_release(Relation rel);

/*
 * The leases of a backend are idle between its transactions (the registry may take them away). The first row of a transaction into a table calls wake, which takes the lease back, or, where it was taken
 * away, drops the run of the pool of the table: the rows of a transaction never go to a run that no lease protects. A call costs a count while no lease of the backend is idle.
 */
struct SiftF2Store;
extern int	sift_tbl_vm_idle_leases;
extern void sift_tbl_vm_lease_wake(Relation rel, struct SiftF2Store *store);

/* The 32 bits of the transaction of fx that a record of the map names as the newest one its bits hide from no snapshot; InvalidTransactionId where no snapshot can still need it to be waited for */
extern TransactionId sift_vm_horizon_xid(FullTransactionId fx, FullTransactionId next);

/* Clears the bits of the vblock before the delete or the update of a row of it is staged; an ERROR where the table has a map and the server cannot log it */
extern void sift_tbl_vm_clear(Relation rel, BlockNumber vblock);

typedef struct SiftVmClearRange
{
	BlockNumber lo;
	BlockNumber hi;
} SiftVmClearRange;

extern void sift_tbl_vm_clear_ranges(Relation rel, SiftVmClearRange *ranges, int n);

extern void sift_tbl_vm_note_orphans(Relation rel);

typedef struct SiftVmOrphanPrep SiftVmOrphanPrep;

/* What VACUUM read of the orphan count of a relation (table/f2/vm/orphan_count.c) */
typedef struct SiftVmOrphanSeen
{
	uint32		orphans;
	bool		swept;			/* swept since the server started: orphans counts every one */
	uint64		made;			/* the entry read, 0: none (nothing was counted) */
} SiftVmOrphanSeen;

/* The relation may hold orphans that no sweep since met */
static inline bool
sift_vm_orphans_pending(SiftVmOrphanSeen seen)
{
	return seen.orphans != 0 || !seen.swept;
}

/*
 * Prepares live-row bitmaps of clean partial vblocks before VACUUM's final dead-TID index_bulk_delete pass when an orphan/abort may exist, so dead TIDs and orphan index entries
 * are deleted in one index pass. Returns NULL when no orphan sweep is needed or possible.
 */
extern SiftVmOrphanPrep *sift_tbl_vm_orphan_prep(Relation rel, FullTransactionId oldest, SiftVmOrphanSeen *seen);
extern bool sift_tbl_vm_orphan_prep_reaped(ItemPointer itemptr, const SiftVmOrphanPrep *prep);
extern bool sift_tbl_vm_orphan_prep_complete(const SiftVmOrphanPrep *prep);
extern void sift_tbl_vm_orphan_prep_free(SiftVmOrphanPrep *prep);

/* Sweeps orphans before marking clean, closed vblocks visible and frozen. False leaves budgeted work for another pass. */
extern bool sift_tbl_vm_vacuum_opts(Relation rel, FullTransactionId oldest, FullTransactionId freeze, Relation *indexes, int nindexes, IndexBulkDeleteResult **stats, BufferAccessStrategy bstrategy, bool already_swept, SiftVmOrphanSeen seen, bool skip_indexes);

/* The all visible and all frozen vblocks, of the vblocks that hold a row, as of the last VACUUM (as pg_class holds them in blocks, scaled to the size of the file) */
extern void sift_tbl_vm_fractions(Relation rel, BlockNumber nblocks, BlockNumber *allvisible, BlockNumber *allfrozen, double *allvisfrac);

/* Per-relation orphan counts (table/f2/vm/orphan_count.c): a writer makes the entry of its table before it hands out a TID, and an abort or a lost speculative
 * insertion notes an orphan. None of them fails: a table with no entry is swept by its next VACUUM */
extern void sift_tbl_vm_orphan_ensure(Oid relid);
extern void sift_tbl_vm_orphan_note(Oid relid);
/* For an abort or an exit: nothing is allocated, an entry that is gone needs no note */
extern void sift_tbl_vm_orphan_note_ensured(Oid relid);
/* The table is dropped: one this transaction wrote takes an orphan, for a rollback of a prepared drop keeps it without the rows it staged */
extern void sift_tbl_vm_orphan_dropping(Oid relid);
/* For VACUUM: the count, made when missing */
extern SiftVmOrphanSeen sift_tbl_vm_orphan_read(Relation rel);
/* VACUUM swept every vblock after it read seen: records the sweep, and clears the count unless an orphan was noted since (false: the meta keeps its mark) */
extern bool sift_tbl_vm_orphan_clear(Relation rel, SiftVmOrphanSeen seen);

/* Vblock recycling (table/f2/vm/recycle.c): reuses completely empty closed vblocks before bumping Block-0 next_vblock */
extern void sift_tbl_vm_recycle_init(void);
extern BlockNumber sift_tbl_vm_recycle_pop(Relation rel, uint64 want, uint64 min_want, uint64 *got, uint64 *resv_token);
extern void sift_tbl_vm_recycle_confirm(const RelFileLocator *loc, uint64 resv_token);
extern uint64 sift_tbl_vm_recycle_gen(Relation rel);
extern void sift_tbl_vm_recycle_drain_runs(Relation rel);
extern void sift_tbl_vm_recycle_resv_floor(Relation rel, uint64 *floor);
extern void sift_tbl_vm_recycle_drop_rel(const RelFileLocator *loc);
extern void sift_tbl_vm_recycle_drop_db(Oid db);
extern void sift_tbl_vm_recycle_sweep(Relation rel, uint64 limit, uint64 pop_gen_start, SiftVmClearRange *occ, int nocc);

#endif							/* SIFT_TBL_F2_VM_H */
