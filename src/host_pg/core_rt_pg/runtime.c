#include "host_pg/ffi_pg.h"
#include "core/pg/memory.h"
#include "core/pg/extension.h"
#include "executor/instrument.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/acl.h"
#include "utils/timestamp.h"
#include <stdarg.h>
#include "access/nbtxlog.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_control.h"
#include "catalog/pg_depend.h"
#include "commands/defrem.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/planner.h"
#include "postmaster/interrupt.h"
#include "replication/slot.h"
#include "replication/walsender_private.h"
#if PG_VERSION_NUM >= 180000
#include "storage/aio_internal.h"
#endif
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "agg/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/planning.h"
#include "col/f2/derived/derived.h"
#include "col/f2/vacuum/ffi.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/store/int.h"
#include "core/f2/ffi.h"
#include "core/maint/maint.h"
#include "core/pg.h"
#include "core/quarantine/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#define CRT_READ(proto) extern proto; proto {
#define CRT_QUERY(proto, ...) extern proto; proto { __VA_ARGS__ }

extern uint64 sift_crt_pg_lock_held(void);
uint64 sift_crt_pg_lock_held(void)
{
	if (InterruptHoldoffCount > 0)
		return 1;
	for (int i = 0; i < NUM_LOCK_PARTITIONS; i++) {
		dlist_iter it;
		dlist_foreach(it, &MyProc->myProcLocks[i]) {
			const PROCLOCK *lk = dlist_container(PROCLOCK, procLink, it.cur);
			const LOCKTAG *tg = &lk->tag.myLock->tag;
			if (lk->holdMask && tg->locktag_type == LOCKTAG_ADVISORY && (tg->locktag_field4 == SIFT_PART_CHANGE || (tg->locktag_field4 == SIFT_PART_FLUSH && (lk->holdMask & LOCKBIT_ON(ExclusiveLock)))))
				return 1;
		}
	}
	return 0;
}
CRT_READ(uint64 sift_crt_pg_combiner_layout(const void *p0))
	size_t o[4] = {sizeof(SiftManifestCommitCombiner), offsetof(SiftManifestCommitCombiner, queues), sizeof(SiftCombQueue), offsetof(SiftManifestCommitCombiner, slots)};
	memcpy((void *) p0, o, sizeof(o));
	return 0;
}
CRT_QUERY(uint64 sift_crt_pg_lock_id(Relation p0, const void *p1), return (memcpy((void *) p1, &p0->rd_lockInfo.lockRelId, sizeof(LockRelId)), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_no_xmin(void), return (!TransactionIdIsValid(MyProc->xmin) || (MyProc->statusFlags & PROC_XMIN_FLAGS) != 0);)
extern uint64 sift_crt_pg_standby_xmin(void);
uint64 sift_crt_pg_standby_xmin(void)
{
	TransactionId oldest = InvalidTransactionId;
#ifdef SIFT_TESTING
		if (sift_test_cut_with_standby)
			return U64FromFullTransactionId(InvalidFullTransactionId);
#endif
		if (ReplicationSlotCtl != NULL && max_replication_slots > 0) {
			ReplicationSlot *slots = (ReplicationSlot *) ((char *) ReplicationSlotCtl + offsetof(ReplicationSlotCtlData, replication_slots));
			LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
			for (int i = 0; i < max_replication_slots; i++) {
				TransactionId xm;
				if (!slots[i].in_use || !SlotIsPhysical(&slots[i]))
					continue;
				SpinLockAcquire(&slots[i].mutex);
				xm = TransactionIdIsValid(slots[i].effective_xmin) ? slots[i].effective_xmin : slots[i].data.xmin;
				SpinLockRelease(&slots[i].mutex);
				if (TransactionIdIsValid(xm) && (!TransactionIdIsValid(oldest) || TransactionIdPrecedes(xm, oldest)))
					oldest = xm;
			}
			LWLockRelease(ReplicationSlotControlLock);
		}
		if (WalSndCtl != NULL && max_wal_senders > 0)
			for (int i = 0; i < max_wal_senders; i++) {
				WalSnd *w = &WalSndCtl->walsnds[i];
				pid_t pid;
				XLogRecPtr ap, rc;
				SpinLockAcquire(&w->mutex);
				pid = sift_standby_sender_active(w) ? w->pid : 0;
				ap = w->apply;
				rc = Max(w->write, w->flush);
				SpinLockRelease(&w->mutex);
				if (pid == 0 || (XLogRecPtrIsInvalid(ap) && !XLogRecPtrIsInvalid(rc)))
					continue;
				LWLockAcquire(ProcArrayLock, LW_SHARED); {
					PGPROC *pr = BackendPidGetProcWithLock(pid);
					if (pr != NULL && TransactionIdIsValid(pr->xmin) && (!TransactionIdIsValid(oldest) || TransactionIdPrecedes(pr->xmin, oldest)))
						oldest = pr->xmin;
				}
				LWLockRelease(ProcArrayLock);
			}
		return TransactionIdIsValid(oldest) ? U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), oldest)) : U64FromFullTransactionId(InvalidFullTransactionId);
}
CRT_READ(uint64 sift_crt_pg_can_interrupt(void))
	return (CritSectionCount == 0 && IsTransactionState()
#if PG_VERSION_NUM >= 180000
	&& (pgaio_my_backend == NULL || pgaio_my_backend->handed_out_io == NULL)
#endif
	);
}
CRT_QUERY(uint64 sift_crt_pg_dir_unlocked(void), return (SIFT_DIR_TEST_UNLOCKED(), (uint64) 0);)
CRT_QUERY(uint64 sift_crt_pg_barrier(SiftParBarrier *p0, void **p1), return (((p1)[0] = &p0->joined), ((p1)[1] = &p0->aborted), (uint64) 0);)
CRT_READ(void sift_crt_pg_error_context(const char *what, const char *name, bool segmented, uint64 segment))
	if (segmented)
		errcontext("sift %s \"%s\", segment %llu", what, name, (unsigned long long) segment);
	else
		errcontext("sift %s \"%s\"", what, name);
}
CRT_READ(uint64 sift_crt_pg_worker_context(const char *p0))
	errcontext("sift maintenance worker of index \"%s\"", p0);
	return 0;
}
