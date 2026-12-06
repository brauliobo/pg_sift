/*
 * core/horizon.c - the xid horizon of the table of an index (core/horizon.h).
 */
#include "core/host.h"

#include "access/transam.h"
#include "miscadmin.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "storage/procarray.h"

#include "core/catname.h"
#include "core/horizon.h"
#include "core/part_lock.h"

#define MAX_VACUUM_READ_HOLDS 32

typedef struct VacuumReadHold
{
	LockRelId	lock_rel;
	uint32		depth;
	FullTransactionId fence;
	bool		block_all;
} VacuumReadHold;

static VacuumReadHold vacuum_holds[MAX_VACUUM_READ_HOLDS];

static bool
lockrel_eq(LockRelId a, LockRelId b)
{
	return a.dbId == b.dbId && a.relId == b.relId;
}

static VacuumReadHold *
hold_find(LockRelId lock_rel, bool create)
{
	VacuumReadHold *free_slot = NULL;

	for (int i = 0; i < MAX_VACUUM_READ_HOLDS; i++)
	{
		if (vacuum_holds[i].depth > 0 && lockrel_eq(vacuum_holds[i].lock_rel, lock_rel))
			return &vacuum_holds[i];
		if (vacuum_holds[i].depth == 0 && free_slot == NULL)
			free_slot = &vacuum_holds[i];
	}
	if (!create || free_slot == NULL)
		return NULL;
	*free_slot = (VacuumReadHold) {.lock_rel = lock_rel};
	return free_slot;
}

bool
sift_horizon_removable(Relation index, FullTransactionId xid)
{
	Relation	heap;
	bool		removable;

	if (index->rd_rel->relkind != RELKIND_INDEX)
		return GlobalVisCheckRemovableFullXid(index, xid);
	heap = sift_relation_get(index->rd_index->indrelid);
	removable = GlobalVisCheckRemovableFullXid(heap, xid);
	RelationClose(heap);
	return removable;
}

static void
vacuum_read_acquire(Relation index, bool pin_existing)
{
	LOCKTAG		tag;
	LockRelId	lr = index->rd_lockInfo.lockRelId;
	VacuumReadHold *h;

	SET_LOCKTAG_PAGE(tag, lr.dbId, lr.relId, SIFT_F2_VACUUM_READ_LOCK_BLKNO);
	if (!LockHeldByMe(&tag, ShareLock, false))
	{
		h = hold_find(lr, false);
		if (h != NULL)
			h->depth = 0;
	}
	LockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock);
	h = hold_find(lr, true);
	if (h == NULL)
		return;
	if (h->depth == 0)
	{
		h->block_all = pin_existing;
		h->fence = pin_existing ? InvalidFullTransactionId : sift_horizon(index);
	}
	else if (pin_existing)
		h->block_all = true;
	h->depth++;
}

void
sift_horizon_vacuum_read_begin(Relation index)
{
	vacuum_read_acquire(index, false);
}

void
sift_horizon_vacuum_read_pin(Relation index)
{
	vacuum_read_acquire(index, true);
}

void
sift_horizon_vacuum_read_end(Relation index)
{
	VacuumReadHold *h = hold_find(index->rd_lockInfo.lockRelId, false);

	if (h != NULL && h->depth > 0)
		h->depth--;
	UnlockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock);
}

void
sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel)
{
	LOCKTAG		tag;
	VacuumReadHold *h = hold_find(lock_rel, false);

	if (h != NULL && h->depth > 0)
		h->depth--;
	SET_LOCKTAG_PAGE(tag, lock_rel.dbId, lock_rel.relId, SIFT_F2_VACUUM_READ_LOCK_BLKNO);
	if (LockHeldByMe(&tag, ShareLock, false))
		LockRelease(&tag, ShareLock, false);
}

bool
sift_horizon_read_guard(Relation index)
{
	bool		guarded = !TransactionIdIsValid(MyProc->xmin) || (MyProc->statusFlags & PROC_XMIN_FLAGS) != 0;

	if (guarded)
		sift_horizon_vacuum_read_pin(index);
	return guarded;
}

void
sift_horizon_read_unguard(Relation index, bool guarded)
{
	if (guarded)
		sift_horizon_vacuum_read_end(index);
}

bool
sift_horizon_vacuum_reading(Relation index)
{
	LOCKTAG		tag;

	SET_LOCKTAG_PAGE(tag, index->rd_lockInfo.lockRelId.dbId, index->rd_lockInfo.lockRelId.relId, SIFT_F2_VACUUM_READ_LOCK_BLKNO);
	if (LockHeldByMe(&tag, ShareLock, false))
		return true;
	if (!ConditionalLockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock))
		return true;
	UnlockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock);
	return false;
}

bool
sift_horizon_vacuum_reading_other(Relation index, FullTransactionId *self_fence)
{
	LOCKTAG		tag;

	*self_fence = InvalidFullTransactionId;
	if (!ConditionalLockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock))
		return true;
	UnlockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock);
	if (IsInParallelMode())
		return true;
	SET_LOCKTAG_PAGE(tag, index->rd_lockInfo.lockRelId.dbId, index->rd_lockInfo.lockRelId.relId, SIFT_F2_VACUUM_READ_LOCK_BLKNO);
	if (LockHeldByMe(&tag, ShareLock, false))
	{
		const VacuumReadHold *h = hold_find(index->rd_lockInfo.lockRelId, false);

		if (h == NULL || h->depth == 0 || h->block_all || !FullTransactionIdIsValid(h->fence))
			return true;
		*self_fence = h->fence;
		return false;
	}
	return false;
}

FullTransactionId
sift_horizon(Relation index)
{
	Relation	heap = index->rd_rel->relkind == RELKIND_INDEX ? sift_relation_get(index->rd_index->indrelid) : index;
	TransactionId oldest = GetOldestNonRemovableTransactionId(heap);

	if (heap != index)
		RelationClose(heap);
	return FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), oldest);
}
