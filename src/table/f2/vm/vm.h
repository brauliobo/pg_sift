/*
 * table/f2/vm/vm.h - the visibility map of a sift_table: which virtual blocks an index-only scan may trust without asking the table.
 *
 * A vblock is all visible when no snapshot can need the table to tell it more about its rows: (V1) it is closed, no backend may still put a row in it (below the least lease of the table, and below
 * the vblocks reserved so far) and it is full, so that no address was taken and given up (an index entry for a row that was never written); (V2) no slab holds a row of it; (V3) every part with a row of it is sealed for its inserters and older than the oldest transaction; (V4) no deletion vector
 * or pending delete may still stand for a row of it whose address an index has (a vector settled and cleaned out of the indexes is fine); (V5) no column delta chain touches it. Rows go
 * to a vblock only once, so the bit is never made untrue by an insert, and a delete or an update clears it first (sift_tbl_vm_clear).
 *
 * VACUUM sets the bits under a share lock on the table, which no writer holds: the state it reads is the state of the table, nothing is staged in a backend that it cannot see.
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
 * The run of vblocks [lo, hi) a backend reserved for its inserts, and the vblock it fills now: the lease VACUUM reads. open takes the slot (where the registry has none, the backend
 * gives back its least recently used lease and run, or goes without a lease); set publishes a run; roll moves lo as the vblock fills. The leases of a file that is gone are let go when the backend takes another.
 */
extern void sift_tbl_vm_lease_open(Relation rel);
extern void sift_tbl_vm_lease_set(Relation rel, uint64 lo, uint64 hi);
extern void sift_tbl_vm_lease_roll(Relation rel, uint64 open_vblock);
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

typedef struct SiftTblVmSwept SiftTblVmSwept;

/* Sweeps orphan index entries (aborted staged inserts or compacted holes) in clean partial vblocks below the lease floor so VACUUM can mark them all visible */
extern SiftTblVmSwept *sift_tbl_vm_sweep_orphans(Relation rel, FullTransactionId oldest, Relation *indexes, int nindexes, IndexBulkDeleteResult **stats, BufferAccessStrategy bstrategy);
extern void sift_tbl_vm_swept_free(SiftTblVmSwept *swept);

/*
 * VACUUM's pass, after the indexes were cleaned of the rows that are dead for everyone and the parts were compacted: sets the bits of the vblocks that are all visible (and all frozen)
 * and stores the counts in the metapage. Where a writer holds the table it sets nothing and keeps the counts it had.
 */
extern void sift_tbl_vm_vacuum(Relation rel, FullTransactionId oldest, FullTransactionId freeze, const SiftTblVmSwept *swept);

/* The all visible and all frozen vblocks, of the vblocks that hold a row, as of the last VACUUM (as pg_class holds them in blocks, scaled to the size of the file) */
extern void sift_tbl_vm_fractions(Relation rel, BlockNumber nblocks, BlockNumber *allvisible, BlockNumber *allfrozen, double *allvisfrac);

#endif							/* SIFT_TBL_F2_VM_H */
