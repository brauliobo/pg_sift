/*
 * table/f2/lock/rowlock.h - tier 1 of the row locks of a sift_table: 256 stripes of shared memory, 128 bytes an entry, no WAL.
 *
 * An entry names one row (relation file and address). It holds the shared lockers, the updater with the successor address while EvalPlanQual may still ask for it, the latest column
 * delta of the row, and a speculative insertion token. The entry of a committed update stays until the updater is older than every snapshot (GlobalVis), so that a waiter woken
 * by the commit finds the successor. A transaction that locks more than SIFT_ROWLOCK_ESCALATE_AT rows holds the partition or the relation instead (f2_lock_esc.h).
 */
#ifndef SIFT_TBL_F2_ROWLOCK_H
#define SIFT_TBL_F2_ROWLOCK_H

#include "postgres.h"

#include "access/multixact.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "port/pg_bitutils.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"

#define SIFT_ROWLOCK_PARTITIONS		256
#define SIFT_ROWLOCK_INLINE_MAX		8
#define SIFT_ROWLOCK_BUCKETS		64	/* entries a stripe holds in the table; the ones past them are chunks of the area (f2_lock_ovf.h) */

#define SIFT_ROWLOCK_UPDATE_CHAIN	(UINT16_C(1) << 0)	/* updated_tid is valid */
#define SIFT_ROWLOCK_SPECULATIVE	(UINT16_C(1) << 1)	/* an ON CONFLICT insert of the row is in flight */
#define SIFT_ROWLOCK_COMMITTED_UPD	(UINT16_C(1) << 2)	/* the updater committed; kept until GlobalVis for EvalPlanQual */
#define SIFT_ROWLOCK_DELETED		(UINT16_C(1) << 3)	/* the row was deleted, not updated */
#define SIFT_ROWLOCK_COL_DELTA		(UINT16_C(1) << 4)	/* the latest update of the address is a column delta: the address stays valid */
#define SIFT_ROWLOCK_PREPARE_HELD	(UINT16_C(1) << 5)	/* a holder or the updater is a prepared transaction: reclaimed when it ends */
#define SIFT_ROWLOCK_STAGED_INSERT	(UINT16_C(1) << 6)	/* the row is in the stage of its inserter (updater_fxid), not in a part yet (table/f2/spec.h) */
#define SIFT_ROWLOCK_NEED_FLUSH		(UINT16_C(1) << 7)	/* a probe of a dirty snapshot asked the inserter to write the stage */

#define SIFT_ROWLOCK_LAST_LOCKER	(UINT16_C(1) << 8)	/* nobody holds the row now; updater_fxid is the last transaction that did, for the xmax of the row: the first entry a full stripe gives up */

#define SIFT_ROWLOCK_ENDING_FLAGS	(SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_COL_DELTA)
/* an entry a coarse lock does not stand for: the unique checks of others find a staged insert only there */
#define SIFT_ROWLOCK_PROTECT_ON_ESC	(SIFT_ROWLOCK_SPECULATIVE | SIFT_ROWLOCK_STAGED_INSERT)

#ifdef SIFT_LOCK_ESC_STANDALONE
#else
#endif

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

/* No transaction holds the row: an entry a holder still has is kept, whatever its committed update */

/* The xmax the locks of a held row leave: its first holder, or the MultiXactId of the holders past the room of the entry */

typedef struct SiftRowLockStripe
{
	SiftRowLockEntry entries[SIFT_ROWLOCK_BUCKETS];
} SiftRowLockStripe;

/* The outcome of a lock request: granted, or why not (the transaction to wait for, the successor of an updated row); stripe_full: the area has no memory for an entry, the caller escalates */
typedef struct SiftRowLockResult
{
	TM_Result	result;
	TransactionId xid;
	CommandId	cid;
	uint64		updated_tid;
	bool		stripe_full;
	bool		added;			/* the (sub)transaction did not hold the row before: the request made it a holder */
	int			prev_mode;		/* the mode its holder had before the request, -1 for none: below the mode asked for, the request raised it */
} SiftRowLockResult;

/* What the entry of the row says to its system columns: the transaction that last locked it, and the writer of a column delta that did not commit yet (then the row has no xmax) */
typedef struct SiftRowLockPeek
{
	TransactionId locker;
	TransactionId delta_xid;
	CommandId	delta_cid;
} SiftRowLockPeek;

#endif							/* SIFT_TBL_F2_ROWLOCK_H */
