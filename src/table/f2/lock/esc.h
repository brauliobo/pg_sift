/*
 * table/f2/lock/esc.h - tiers 2 and 3 of the row locks of a sift_table: the partition and the relation held for a transaction, its subtransactions and its prepare.
 *
 * Tier 1 (f2_rowlock.h) is a row entry in shared memory. A transaction that locks SIFT_ROWLOCK_ESCALATE_AT rows of a partition, or finds no memory for an entry (f2_lock_ovf.h), holds the partition (tier 2A) and, after
 * SIFT_ROWLOCK_PART_TO_REL_AT partitions of a relation, the relation (tier 2B): a page lock of the relation at a virtual block (core/part_lock.h), so that the deadlock detector sees every wait.
 * Every row locker holds the page locks of its relation and partition in an intention mode, once, before it takes an entry: the intention modes (1..3) are compatible with each other, so the rows
 * are arbitrated by the entries; a coarse holder conflicts with exactly the row lockers whose mode conflicts with its own (sift_esc_modes_conflict). A plain read takes no lock of either tier.
 * The table below the stripes is the directory of the coarse holders: whom a NOWAIT or SKIP LOCKED request names as the one in its way, and what a prepared transaction left behind.
 *
 * Without the shared table (no room in /dev/shm) every row lock is a coarse lock of the partition or the relation (SIFT_LOCK_BACKEND_PGLM): the lock manager of the server does all of it.
 *
 * While nobody holds or asks for a coarse lock of a partition or relation (the count of coarse locks of its stripe of the directory is zero), the intention of a row locker is a record in a slot of
 * its own in shared memory (fast_intent.c) and not a page lock: a row locker that holds a few rows takes nothing of the lock manager. A request for a coarse lock raises the count, waits for the
 * transactions of the conflicting records the way a request for a transaction does (XactLockTableWait, so that the deadlock detector sees the wait), and then takes the page lock.
 */
#ifndef SIFT_TBL_F2_LOCK_ESC_H
#define SIFT_TBL_F2_LOCK_ESC_H

#include "postgres.h"

#include "storage/lmgr.h"

#include "core/part_lock.h"
#include "table/f2/lock/ovf.h"
#include "table/f2/lock/rowlock.h"

#define SIFT_LOCK_REL_KEY_BLKNO		0xFFFFD000U		/* the key block of the whole relation (the row block is SIFT_LOCK_REL_BULK_BLKNO) */
#define SIFT_LOCK_PART_KEY_BASE		0xFFFFD001U		/* the key block of one partition, the row block of which is SIFT_LOCK_PART_ESC_BLKNO */

StaticAssertDecl(SIFT_LOCK_PART_KEY_BASE + SIFT_LOCK_PART_ESC_SLOTS <= SIFT_LOCK_REL_BULK_BLKNO, "the key blocks end before the row blocks of the escalation");
StaticAssertDecl(SIFT_LOCK_REL_KEY_BLKNO >= 0xFFFF0000U, "the key blocks are above the blocks of a relation");

#define SIFT_ROWLOCK_ESCALATE_AT	32768	/* rows of one partition a transaction locks one by one before it holds the partition */
#define SIFT_ROWLOCK_REL_ROW_CAP	32768	/* rows of one relation, over all its partitions, before the heaviest partition is held, fewer where sift.backend_cache_kb is small */
#define SIFT_ROWLOCK_PART_TO_REL_AT	16		/* partitions of one relation held before the relation is */
#define SIFT_ROWLOCK_RETRY_ROWS		256		/* rows a NOWAIT or SKIP LOCKED request goes on one by one after the partition was refused before it asks again */

#define SIFT_FAST_SHARDS 16
#define SIFT_ESC_STRIPES			16
#define SIFT_ESC_BUCKETS			256
#define SIFT_ESC_PART_ALL			UINT64CONST(0)	/* the whole relation; a partition id is 1 or more */
#define SIFT_ESC_FLAG_ACTIVE		(UINT8_C(1) << 0)
#define SIFT_ESC_FLAG_PREPARED		(UINT8_C(1) << 1)	/* the holder is a prepared transaction: gone when it ends */

typedef struct pg_attribute_aligned(64) SiftPartEscEntry
{
	RelFileLocator locator;		/* 12 */
	uint32		pad0;
	uint64		part_id;		/* SIFT_ESC_PART_ALL: the relation */
	TransactionId top_xid;
	TransactionId sub_eff_xid;	/* the (sub)transaction that took the lock */
	SubTransactionId subxid;
	uint8		mode;			/* LockTupleMode */
	uint8		flags;
	uint16		pad1;
	uint8		reserved[24];
} SiftPartEscEntry;

StaticAssertDecl(sizeof(SiftPartEscEntry) == 64, "SiftPartEscEntry must occupy one cache line");

/* The lock of a stripe of the directory, the entries in use and the coarse locks held or asked for of the keys that hash to it, in one cache line */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftEscStripeHdr
{
	LWLock		lock;
	pg_atomic_uint32 coarse_active;
	uint32		n;
} SiftEscStripeHdr;

StaticAssertDecl(sizeof(SiftEscStripeHdr) == PG_CACHE_LINE_SIZE, "the header of a stripe of the directory is one cache line");

/* The one named segment of the table: both tiers and their locks, and after it the fast intentions and the dynamically sized coarse directory stripes */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftFastCounts
{
	pg_atomic_uint32 active[SIFT_ESC_STRIPES];
} SiftFastCounts;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockShmLayout
{
	SiftRowLockTable rows;
	SiftEscStripeHdr esc[SIFT_ESC_STRIPES];
	SiftFastCounts fast[SIFT_FAST_SHARDS];
	pg_atomic_uint32 prepared_epoch;	/* the PREPAREs of transactions that held row locks: a backend that found no prepared one asks again when it moved */
	uint32		esc_buckets;
	pg_atomic_uint64 dir_overflows;		/* DIR_PUBLISH stripe-full fallback count */
} SiftRowLockShmLayout;

StaticAssertDecl(sizeof(SiftRowLockShmLayout) % PG_CACHE_LINE_SIZE == 0, "SiftRowLockShmLayout must end on a cache line");

/* A transition of the locks of a (sub)transaction, to undo when it rolls back: what the relation or partition held before it */

/*
 * The directory of the coarse holders (esc.c) as fast_intent.c reads it with no lock of a stripe held while it asks whether a transaction runs: sift_esc_in_the_way is a transaction of another
 * process, still running, that holds the key (or the relation of a partition) coarsely or records an intention that conflicts with the modes; sift_esc_dir_reap removes the holders that ended.
 */
extern Size sift_fast_intent_bytes(void);
extern void sift_fast_intent_init(SiftRowLockShmLayout *s);
extern void sift_esc_init(void);
extern uint32 sift_esc_buckets(const SiftRowLockShmLayout *s);
extern SiftPartEscEntry *sift_esc_entries(SiftRowLockShmLayout *s, uint32 si);
#ifdef SIFT_TESTING
extern int	sift_test_esc_buckets;
#endif

#endif							/* SIFT_TBL_F2_LOCK_ESC_H */
