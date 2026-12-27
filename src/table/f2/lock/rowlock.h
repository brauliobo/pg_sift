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

/* No transaction holds the row: an entry a holder still has is kept, whatever its committed update */

/* The xmax the locks of a held row leave: its first holder, or the MultiXactId of the holders past the room of the entry */

typedef struct SiftRowLockStripe
{
	SiftRowLockEntry entries[SIFT_ROWLOCK_BUCKETS];
} SiftRowLockStripe;

#endif							/* SIFT_TBL_F2_ROWLOCK_H */
