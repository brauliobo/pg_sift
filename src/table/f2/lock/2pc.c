/*
 * table/f2/lock/2pc.c - the row locks of a prepared transaction in the lock manager of the server (f2_lock_2pc.h).
 */
#include "postgres.h"

#include "access/twophase.h"
#include "storage/itemptr.h"
#include "storage/lmgr.h"
#include "storage/lock.h"

#include "table/f2/lock/2pc.h"
#include "table/f2/lock/esc.h"
#include "table/f2/lock/int.h"
#include "table/f2/lock/mxid.h"

static LOCKMODE
lock_mode(LockTupleMode mode)
{
	static const LOCKMODE map[4] = {AccessShareLock, RowShareLock, ExclusiveLock, AccessExclusiveLock};

	return map[mode];
}

static LOCKTAG
tuple_tag(Oid dbid, Oid relid, uint64 tid)
{
	LOCKTAG		tag;

	SET_LOCKTAG_TUPLE(tag, dbid, relid, (BlockNumber) (tid >> 16), (OffsetNumber) (tid & 0xFFFF));
	return tag;
}

static LOCKTAG
marker_tag(Oid dbid, Oid relid)
{
	LOCKTAG		tag;

	SET_LOCKTAG_PAGE(tag, dbid, relid, SIFT_F2_ROW_2PC_LOCK_BLKNO);
	return tag;
}

static void
sift_lock_2pc_hold(Oid dbid, Oid relid, uint64 tid, LockTupleMode mode, bool first_of_relation)
{
	LOCKTAG		tuple = tuple_tag(dbid, relid, tid);
	LOCKTAG		marker = marker_tag(dbid, relid);

	(void) LockAcquire(&tuple, lock_mode(mode), false, false);
	if (first_of_relation)
		(void) LockAcquire(&marker, RowShareLock, false, false);
}

void
sift_lock_2pc_prepare_row(const SiftTouched *t)
{
	SiftRowLockTable *rows = sift_tbl_rowlock_map();
	int			si = sift_rowlock_stripe_of(&t->key);
	SiftRowLockEntry *e;
	SiftMxMembers members = SIFT_MX_NONE;
	MultiXactId overflow = InvalidMultiXactId;
	int			mode = -1;
	Oid			dbid,
				relid;
	bool		first;

	sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
	e = sift_rowlock_find(rows, si, &t->key);
	if (e != NULL)
	{
		mode = sift_hold_held_mode(e);
		overflow = e->overflow_mxid;
	}
	sift_tbl_rowlock_unlock(si);
	if (MultiXactIdIsValid(overflow))
	{
		sift_mx_read(&members, overflow);
		mode = Max(mode, sift_mx_held_mode(&members));
		sift_mx_free(&members);
	}
	if (mode >= 0 && sift_esc_prepared_ids(&t->key.locator, &dbid, &relid, &first))
		sift_lock_2pc_hold(dbid, relid, t->key.tid, (LockTupleMode) mode, first);
}

void
sift_lock_2pc_mark_prepared(void)
{
	SiftRowLockTable *rows = sift_tbl_rowlock_map();

	for (uint32 i = 0; i < sift_touched_count(); i++)
	{
		const SiftRowLockKey k = sift_touched_key(i);
		int			si = sift_rowlock_stripe_of(&k);
		SiftRowLockEntry *e;

		sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
		if ((e = sift_rowlock_find(rows, si, &k)) != NULL)
			e->flags |= SIFT_ROWLOCK_PREPARE_HELD;
		sift_tbl_rowlock_unlock(si);
	}
}

bool
sift_lock_2pc_present(Oid dbid, Oid relid)
{
	LOCKTAG		marker = marker_tag(dbid, relid);
	VirtualTransactionId *holders;
	int			n;

	holders = GetLockConflicts(&marker, ExclusiveLock, &n);
	pfree(holders);
	return n > 0;
}

TM_Result
sift_lock_2pc_probe(Oid dbid, Oid relid, uint64 tid, LockTupleMode mode, TM_FailureData *tmfd)
{
	LOCKTAG		tuple = tuple_tag(dbid, relid, tid);
	VirtualTransactionId *holders;
	TransactionId prepared = InvalidTransactionId;
	int			n;

	holders = GetLockConflicts(&tuple, lock_mode(mode), &n);
	for (int i = 0; i < n && !TransactionIdIsValid(prepared); i++)
	{
		bool		more;

		prepared = TwoPhaseGetXidByVirtualXID(holders[i], &more);
	}
	pfree(holders);
	tmfd->xmax = prepared;
	return TransactionIdIsValid(prepared) ? TM_BeingModified : TM_Ok;
}
