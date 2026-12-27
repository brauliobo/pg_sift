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

#endif							/* SIFT_TBL_F2_VM_H */
