/*
 * col/f2/scope/par_build.c - paced parallel background rebuild policy for standalone sift_scope indexes.
 *
 * Standalone sift_scope indexes (storage->base != storage->summaries) can run parallel map discovery,
 * granule scans, and merges inside background maintenance workers, bounded by max_parallel_maintenance_workers,
 * max_parallel_workers, heap parallel_workers, sift.max_maint_workers, and maintenance_work_mem.
 * Inline sift_col scopes stay serial under paced background workers, and autovacuum always stays serial.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "postmaster/bgworker.h"
#include "storage/lmgr.h"
#include "utils/rel.h"

#include "col/f2/scope/build_int.h"
#include "core/maint/sched.h"
#include "core/worker.h"

int
sift_f2s_par_bg_workers(const SiftScopeStorage *storage, Relation heap)
{
	const bool	standalone = storage->base != storage->summaries;
	int			workers;
	int			rel_pw;

	/*
	 * Parallel maintenance builds open heap, base and summaries in workers under
	 * AccessShareLock (core/parbuild.c). Because the leader already holds at least
	 * AccessShareLock on each of them, PostgreSQL group locking grants the worker's
	 * AccessShareLock without blocking behind a queued conflicting DDL waiter.
	 */
	if (AmAutoVacuumWorkerProcess() ||
		!IsUnderPostmaster ||
		RecoveryInProgress() ||
		IsInParallelMode() ||
		IsParallelWorker() ||
		IsSubTransaction() ||
		RelationUsesLocalBuffers(heap) ||
		RelationUsesLocalBuffers(storage->base) ||
		RelationUsesLocalBuffers(storage->summaries) ||
		max_parallel_workers <= 0 ||
		max_parallel_maintenance_workers <= 0 ||
		sift_maint_step_lock_waiter())
		return 0;
	if (!CheckRelationLockedByMe(heap, AccessShareLock, true) ||
		!CheckRelationLockedByMe(storage->base, AccessShareLock, true) ||
		!CheckRelationLockedByMe(storage->summaries, AccessShareLock, true))
		return 0;
	if (MyBackendType == B_BG_WORKER &&
		(MyBgworkerEntry == NULL ||
		 (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION) == 0))
		return 0;
	if (!standalone && sift_worker_paced())
		return 0;

	workers = Min(max_parallel_maintenance_workers, max_parallel_workers);
	rel_pw = RelationGetParallelWorkers(heap, -1);
	if (rel_pw >= 0)
		workers = Min(workers, rel_pw);
	if (sift_worker_paced())
	{
		SiftMaintDiag diag;

		if (!sift_maint_async_enabled())
			return 0;
		diag = sift_maint_diag();
		if (diag.configured_max <= 0 || diag.effective_max <= 0)
			return 0;
		workers = Min(workers, diag.effective_max);
	}
	return Max(workers, 0);
}

bool
sift_f2s_par_defer_ok(const SiftScopeStorage *storage, Relation heap, int nmap_meas)
{
	/*
	 * Standalone sift_scope indexes defer unavoidable compact_full_rebuild() to the
	 * parallel full rebuild path even when map measures are present; inline sift_col
	 * scopes keep compact_full_rebuild() in-place when map bindings exist so
	 * incremental refreshes preserve existing map bindings.
	 */
	if (storage->base != storage->summaries)
		return sift_f2s_par_bg_workers(storage, heap) > 0;
	return nmap_meas == 0 && sift_f2s_par_maint_ok(storage, heap);
}
