/*
 * core/xid_cache.h - what a scan, a settle or a compaction asks of the transaction log about a transaction id, remembered.
 *
 * The rows of the small parts and of the slab of a table under write load come from a handful of transactions interleaved by key, so the one-entry cache of the transaction log
 * (cachedFetchXid) misses nearly every row and each miss takes the lock of an SLRU bank. A cache of SIFT_XID_CACHE_SIZE ids, on the stack of the caller, asks the log once for each
 * id: a snapshot never changes its mind about a transaction that is no longer running, and a settle or a compaction asks for what a transaction is at the moment its pass began.
 */
#ifndef SIFT_XID_CACHE_H
#define SIFT_XID_CACHE_H

#include "core/host.h"

#include "access/transam.h"
#include "access/xact.h"
#include "storage/procarray.h"
#include "utils/snapmgr.h"

#define SIFT_XID_CACHE_SIZE		64
#define SIFT_XID_CACHE_PROBES	4

/*
 * The id as a full one, the epoch that of next, the next transaction id read once by the caller; an id that is not normal is the frozen one (epoch 0). A transaction that began after next
 * was read has an id past it: it is of the epoch of next, or of the one after when the ids wrapped in between.
 */
static inline FullTransactionId
sift_xid_fxid_at(FullTransactionId next, TransactionId xid)
{
	TransactionId next_xid = XidFromFullTransactionId(next);

	if (!TransactionIdIsNormal(xid))
		return FullTransactionIdFromEpochAndXid(0, FrozenTransactionId);
	if (TransactionIdPrecedesOrEquals(xid, next_xid))
		return FullTransactionIdFromAllowableAt(next, xid);
	return FullTransactionIdFromEpochAndXid(EpochFromFullTransactionId(next) + (xid < next_xid), xid);
}

/* The greater of two full ids, an invalid one being the least */
static inline FullTransactionId
sift_fxid_max(FullTransactionId a, FullTransactionId b)
{
	return !FullTransactionIdIsValid(a) || FullTransactionIdFollows(b, a) ? b : a;
}

typedef enum SiftXidStatus
{
	SIFT_XSTAT_EMPTY = 0,
	SIFT_XSTAT_COMMITTED,			/* committed before the snapshot: its rows are there for it */
	SIFT_XSTAT_NOT_SEEN,			/* running, or committed after the snapshot: its rows are not there for it */
	SIFT_XSTAT_ABORTED,
	SIFT_XSTAT_SELF,				/* the transaction itself or one of its subtransactions: the command decides */
	SIFT_XSTAT_RUNNING
} SiftXidStatus;

static inline SiftXidStatus
sift_xid_mvcc_status(TransactionId xid, Snapshot snap, bool has_own_xid)
{
	if (has_own_xid && TransactionIdIsCurrentTransactionId(xid))
		return SIFT_XSTAT_SELF;
	if (XidInMVCCSnapshot(xid, snap))
		return SIFT_XSTAT_NOT_SEEN;
	return TransactionIdDidCommit(xid) ? SIFT_XSTAT_COMMITTED : SIFT_XSTAT_ABORTED;
}

static inline bool
sift_xid_mvcc_visible(SiftXidStatus status, CommandId cid, Snapshot snap)
{
	return status == SIFT_XSTAT_COMMITTED || (status == SIFT_XSTAT_SELF && cid < snap->curcid);
}

static inline bool
sift_xid_self_visible(TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid) || TransactionIdDidCommit(xid);
}

/* Probe in-progress first so a concurrent commit cannot be mistaken for an abort. */
static inline SiftXidStatus
sift_xid_foreign_status(TransactionId xid)
{
	if (TransactionIdIsInProgress(xid))
		return SIFT_XSTAT_RUNNING;
	return TransactionIdDidCommit(xid) ? SIFT_XSTAT_COMMITTED : SIFT_XSTAT_ABORTED;
}

static inline SiftXidStatus
sift_xid_dirty_status(TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid) ? SIFT_XSTAT_SELF : sift_xid_foreign_status(xid);
}

/*
 * What a snapshot that is not MVCC sees of a change of the transaction (insert: the row it wrote is there; else: the row it deleted is gone), as heapam_visibility.c judges a tuple: SnapshotSelf the
 * changes of its own transaction and the committed ones, SnapshotDirty those and the inserts that run (whose xid it keeps for the caller to wait on), SnapshotAny every insert that did not abort
 * and no delete, SnapshotNonVacuumable a delete no snapshot can see past, and the others the committed changes and the inserts that run
 */
static inline bool
sift_xid_nonmvcc_sees(Snapshot snap, TransactionId xid, bool insert)
{
	SiftXidStatus status;

	switch (snap->snapshot_type)
	{
		case SNAPSHOT_SELF:
			return sift_xid_self_visible(xid);
		case SNAPSHOT_ANY:
			/* Committed writers need no ProcArrayLock. */
			return insert && (TransactionIdDidCommit(xid) || sift_xid_dirty_status(xid) != SIFT_XSTAT_ABORTED);
		case SNAPSHOT_DIRTY:
			status = sift_xid_dirty_status(xid);
			if (status != SIFT_XSTAT_RUNNING)
				return status != SIFT_XSTAT_ABORTED;
			*(insert ? &snap->xmin : &snap->xmax) = xid;
			return insert;
		case SNAPSHOT_NON_VACUUMABLE:
			if (insert)
				return TransactionIdIsCurrentTransactionId(xid) || TransactionIdIsInProgress(xid) || TransactionIdDidCommit(xid);
			return TransactionIdDidCommit(xid) && sift_vis_removable_xid(snap->vistest, xid);
		default:
			return TransactionIdIsInProgress(xid) ? insert : TransactionIdDidCommit(xid);
	}
}

/* What the snapshot, of any kind, sees of a change of the transaction; an MVCC snapshot of its own transaction compares the command of the change (cid) */
static inline bool
sift_xid_snapshot_sees(Snapshot snap, TransactionId xid, CommandId cid, bool insert)
{
	if (snap->snapshot_type == SNAPSHOT_MVCC)
		return sift_xid_mvcc_visible(sift_xid_mvcc_status(xid, snap, true), cid, snap);
	return sift_xid_nonmvcc_sees(snap, xid, insert);
}

typedef struct SiftXidSlot
{
	TransactionId xid;			/* InvalidTransactionId: free */
	uint8		status;
} SiftXidSlot;

/* What a snapshot sees of a transaction: for the rows of a snapshot of an MVCC kind; any other snapshot (dirty, self, any) is not cached, see sift_xid_nonmvcc_sees */
typedef struct SiftXidCache
{
	Snapshot	snap;
	bool		is_mvcc;
	bool		has_own_xid;	/* the transaction has an xid: only then can an id be its own */
	TransactionId last_xid;		/* the id asked last: a run of rows of one transaction is one comparison */
	uint8		last_status;
	SiftXidSlot slots[SIFT_XID_CACHE_SIZE];
} SiftXidCache;

extern void sift_xid_cache_init(SiftXidCache *c, Snapshot snap);
extern SiftXidStatus sift_xid_cache_status(SiftXidCache *c, TransactionId xid);

static inline bool
sift_xid_visible_cached(SiftXidCache *c, TransactionId xid, CommandId cid, bool insert)
{
	if (c->is_mvcc)
		return sift_xid_mvcc_visible(sift_xid_cache_status(c, xid), cid, c->snap);
	return sift_xid_nonmvcc_sees(c->snap, xid, insert);
}

/* What a settle or a compaction does with the transaction of a row, as of the horizon: nothing a snapshot may still tell from a frozen row, or what has to be kept */
typedef enum SiftHorizonStatus
{
	SIFT_H_EMPTY = 0,
	SIFT_H_COMMITTED_OLD,		/* committed, and before the horizon: no snapshot can tell it from a frozen row */
	SIFT_H_COMMITTED_NEW,		/* committed, not before the horizon */
	SIFT_H_RUNNING,
	SIFT_H_ABORTED
} SiftHorizonStatus;

typedef struct SiftXidHorizonCache
{
	FullTransactionId next;		/* the next transaction id, read once: the epoch of every id asked and the end of what a pass can meet */
	FullTransactionId horizon;
	SiftXidSlot slots[SIFT_XID_CACHE_SIZE];
} SiftXidHorizonCache;

extern void sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon);
extern SiftHorizonStatus sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid);

/* The id is before the horizon (the frozen one always is, an id past next never is) */
static inline bool
sift_xid_horizon_older(const SiftXidHorizonCache *c, TransactionId xid)
{
	return FullTransactionIdPrecedes(sift_xid_fxid_at(c->next, xid), c->horizon);
}

#endif							/* SIFT_XID_CACHE_H */
