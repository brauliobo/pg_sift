/*
 * core/subxact.c - run a callback inside an internal subtransaction (core/subxact.h).
 */
#include "postgres.h"

#include "access/xact.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/sift.h"
#include "core/subxact.h"

static bool
should_rethrow_cancel(const ErrorData *e)
{
	return QueryCancelPending || ProcDiePending ||
		e->sqlerrcode == ERRCODE_QUERY_CANCELED ||
		e->sqlerrcode == ERRCODE_ADMIN_SHUTDOWN;
}

ErrorData *
sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags)
{
	const MemoryContext old_cx = CurrentMemoryContext;
	const ResourceOwner old_owner = CurrentResourceOwner;
	const MemoryContext target_err_cx = err_cx != NULL ? err_cx : old_cx;
	ErrorData *volatile e = NULL;

	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(run_cx != NULL ? run_cx : old_cx);
	SIFT_PG_TRY_QUIET();
	{
		fn(arg);
		if (flags & SIFT_SUBXACT_ROLLBACK)
			RollbackAndReleaseCurrentSubTransaction();
		else
			ReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old_cx);
		CurrentResourceOwner = old_owner;
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo(target_err_cx);
		e = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old_cx);
		CurrentResourceOwner = old_owner;
		if (!(flags & SIFT_SUBXACT_CATCH_CANCEL) && should_rethrow_cancel(e))
		{
			if (InterruptHoldoffCount == 0 && (QueryCancelPending || ProcDiePending))
			{
				FreeErrorData(e);
				CHECK_FOR_INTERRUPTS();
			}
			ReThrowError(e);
		}
	}
	SIFT_PG_END_TRY_QUIET();
	return e;
}
