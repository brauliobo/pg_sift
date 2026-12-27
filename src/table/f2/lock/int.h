/*
 * table/f2/lock/int.h - what the row locks of a transaction touched (f2_lock_touched.c), for f2_lock.c: the rows it holds in tier 1, to give back at its end, the ones of a
 * subtransaction in a list of their own so that its end costs what it holds.
 */
#ifndef SIFT_TABLE_F2_LOCK_INT_H
#define SIFT_TABLE_F2_LOCK_INT_H

#include "postgres.h"

#include "access/xact.h"

#include "table/f2/lock/esc.h"

/* A row the transaction holds in tier 1, as the table gives it back */
typedef struct SiftTouched
{
	SiftRowLockKey key;
	uint64		part_id;		/* 0 for the entries of speculative inserts, whose partition is not known */
	TransactionId xid;
	SubTransactionId subxid;
} SiftTouched;

/* The bytes of the backend a row of tier 1 takes in the table of the transaction, its index aside */
#define SIFT_TOUCHED_ROW_BYTES	24
/* The rows of a chunk of that table, which the first row of the transaction allocates */
#define SIFT_TOUCHED_CHUNK_ROWS	512

/* BufFile sorted-TID spill for large tier-1 transactions (table/f2/lock/spill.c) */
typedef void (*SiftSpillBatchFn) (const SiftTouched *recs, uint32 n, void *arg);
extern void sift_rowlock_spill_reset(void);

#endif
