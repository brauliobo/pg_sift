/*
 * core/horizon.c - the xid horizon of the table of an index (core/horizon.h).
 */
#include "core/host.h"

#include "access/transam.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "replication/slot.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"
#include "storage/lwlock.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "storage/procarray.h"

#include "core/catname.h"
#include "core/dispatch.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/part_lock.h"

#define MAX_VACUUM_READ_HOLDS	32
#define MAX_VACUUM_HOLD_FRAMES	32

typedef struct VacuumHoldFrame
{
	SubTransactionId subxid;
	bool		is_pin;
} VacuumHoldFrame;

typedef struct VacuumReadHold
{
	LockRelId	lock_rel;
	uint32		depth;
	uint32		pin_depth;
	FullTransactionId fence;
	uint32		nframes;
	VacuumHoldFrame frames[MAX_VACUUM_HOLD_FRAMES];
} VacuumReadHold;

static VacuumReadHold vacuum_holds[MAX_VACUUM_READ_HOLDS];
static bool horizon_callbacks_registered;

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
horizon_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (sift_xact_is_end(event))
		memset(vacuum_holds, 0, sizeof(vacuum_holds));
}

static void
horizon_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
	{
		for (int i = 0; i < MAX_VACUUM_READ_HOLDS; i++)
		{
			VacuumReadHold *h = &vacuum_holds[i];
			uint32		kept = 0;

			if (h->depth == 0)
				continue;
			for (uint32 k = 0; k < h->nframes && k < MAX_VACUUM_HOLD_FRAMES; k++)
			{
				if (h->frames[k].subxid == mySubid)
				{
					if (h->depth > 0)
						h->depth--;
					if (h->frames[k].is_pin && h->pin_depth > 0)
						h->pin_depth--;
				}
				else if (kept < MAX_VACUUM_HOLD_FRAMES)
					h->frames[kept++] = h->frames[k];
			}
			h->nframes = kept;
			if (h->depth == 0)
				*h = (VacuumReadHold) {0};
		}
	}
	else if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		for (int i = 0; i < MAX_VACUUM_READ_HOLDS; i++)
		{
			VacuumReadHold *h = &vacuum_holds[i];

			if (h->depth == 0)
				continue;
			for (uint32 k = 0; k < h->nframes; k++)
				if (h->frames[k].subxid == mySubid)
					h->frames[k].subxid = parentSubid;
		}
	}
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
			*h = (VacuumReadHold) {0};
	}
	LockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock);
	sift_xact_touch();
	if (!horizon_callbacks_registered)
	{
		sift_xact_callback(horizon_xact_cb, NULL);
		sift_subxact_callback(horizon_subxact_cb, NULL);
		horizon_callbacks_registered = true;
	}
	h = hold_find(lr, true);
	if (h == NULL)
		return;
	if (h->depth == 0)
	{
		h->pin_depth = 0;
		h->nframes = 0;
		h->fence = pin_existing ? InvalidFullTransactionId : sift_horizon(index);
	}
	else if (!pin_existing && !FullTransactionIdIsValid(h->fence))
		h->fence = sift_horizon(index);
	h->depth++;
	if (pin_existing)
		h->pin_depth++;
	if (h->nframes < MAX_VACUUM_HOLD_FRAMES)
		h->frames[h->nframes++] = (VacuumHoldFrame) {.subxid = GetCurrentSubTransactionId(),.is_pin = pin_existing};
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

static void
vacuum_read_release(LockRelId lr, bool prefer_pin)
{
	VacuumReadHold *h = hold_find(lr, false);

	if (h == NULL || h->depth == 0)
		return;
	h->depth--;
	if (h->nframes > 0)
	{
		uint32		idx = h->nframes - 1;

		if (prefer_pin && h->pin_depth > 0)
		{
			for (uint32 k = h->nframes; k > 0; k--)
				if (h->frames[k - 1].is_pin)
				{
					idx = k - 1;
					break;
				}
		}
		if (h->frames[idx].is_pin && h->pin_depth > 0)
			h->pin_depth--;
		if (idx + 1 < h->nframes)
			memmove(&h->frames[idx], &h->frames[idx + 1], (h->nframes - idx - 1) * sizeof(VacuumHoldFrame));
		h->nframes--;
	}
	else if (h->pin_depth > h->depth)
		h->pin_depth = h->depth;
	if (h->depth == 0)
		*h = (VacuumReadHold) {0};
}

void
sift_horizon_vacuum_read_end(Relation index)
{
	vacuum_read_release(index->rd_lockInfo.lockRelId, false);
	UnlockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock);
}

void
sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel)
{
	LOCKTAG		tag;

	vacuum_read_release(lock_rel, true);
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

	if (self_fence != NULL)
		*self_fence = InvalidFullTransactionId;
	if (!ConditionalLockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock))
		return true;
	UnlockPage(index, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock);
	if (IsInParallelMode())
		return self_fence != NULL;
	SET_LOCKTAG_PAGE(tag, index->rd_lockInfo.lockRelId.dbId, index->rd_lockInfo.lockRelId.relId, SIFT_F2_VACUUM_READ_LOCK_BLKNO);
	if (LockHeldByMe(&tag, ShareLock, false))
	{
		const VacuumReadHold *h = hold_find(index->rd_lockInfo.lockRelId, false);

		if (h == NULL || h->depth == 0 || h->pin_depth > 0 || !FullTransactionIdIsValid(h->fence))
			return true;
		if (self_fence != NULL)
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

XLogRecPtr
sift_standby_replay_floor(void)
{
	XLogRecPtr	floor = PG_UINT64_MAX;

	(void) sift_maint_standby_info(NULL, &floor);
	return floor;
}

FullTransactionId
sift_standby_feedback_horizon(void)
{
	TransactionId oldest = InvalidTransactionId;

#ifdef SIFT_TESTING
	if (sift_test_cut_with_standby)
		return InvalidFullTransactionId;
#endif
	if (ReplicationSlotCtl != NULL && max_replication_slots > 0)
	{
		/* PostgreSQL declares replication_slots[1] because the struct has no other member; index via a decayed pointer so -fstrict-flex-arrays=3 -fsanitize=bounds does not trap on i >= 1. */
		ReplicationSlot *slots = (ReplicationSlot *) ((char *) ReplicationSlotCtl + offsetof(ReplicationSlotCtlData, replication_slots));

		LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
		for (int i = 0; i < max_replication_slots; i++)
		{
			ReplicationSlot *s = &slots[i];
			TransactionId xmin;

			if (!s->in_use || !SlotIsPhysical(s))
				continue;
			SpinLockAcquire(&s->mutex);
			xmin = TransactionIdIsValid(s->effective_xmin) ? s->effective_xmin : s->data.xmin;
			SpinLockRelease(&s->mutex);
			if (TransactionIdIsValid(xmin) &&
				(!TransactionIdIsValid(oldest) || TransactionIdPrecedes(xmin, oldest)))
				oldest = xmin;
		}
		LWLockRelease(ReplicationSlotControlLock);
	}
	if (WalSndCtl != NULL && max_wal_senders > 0)
	{
		for (int i = 0; i < max_wal_senders; i++)
		{
			WalSnd	   *w = &WalSndCtl->walsnds[i];
			pid_t		pid;
			XLogRecPtr	apply,
						received;

			SpinLockAcquire(&w->mutex);
			pid = sift_standby_sender_active(w) ? w->pid : 0;
			apply = w->apply;
			received = Max(w->write, w->flush);
			SpinLockRelease(&w->mutex);
			if (pid == 0 || (XLogRecPtrIsInvalid(apply) && !XLogRecPtrIsInvalid(received)))
				continue;
			LWLockAcquire(ProcArrayLock, LW_SHARED);
			{
				PGPROC	   *proc = BackendPidGetProcWithLock(pid);

				if (proc != NULL)
				{
					TransactionId xmin = proc->xmin;

					if (TransactionIdIsValid(xmin) &&
						(!TransactionIdIsValid(oldest) || TransactionIdPrecedes(xmin, oldest)))
						oldest = xmin;
				}
			}
			LWLockRelease(ProcArrayLock);
		}
	}
	if (!TransactionIdIsValid(oldest))
		return InvalidFullTransactionId;
	return FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), oldest);
}
