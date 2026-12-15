/*
 * core/subxact.c - run a callback inside an internal subtransaction (core/subxact.h).
 */
#include "postgres.h"

#include <stdarg.h>
#include "access/xact.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/errctx.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"
#include "core/subxact.h"

bool
sift_subxact_must_rethrow(const ErrorData *e)
{
	return QueryCancelPending || ProcDiePending ||
		ERRCODE_TO_CATEGORY(e->sqlerrcode) == ERRCODE_OPERATOR_INTERVENTION ||
		e->sqlerrcode == ERRCODE_OUT_OF_MEMORY;
}

void
sift_subxact_rethrow(ErrorData *e)
{
	if (InterruptHoldoffCount == 0 && (QueryCancelPending || ProcDiePending))
		CHECK_FOR_INTERRUPTS();
	sift_error_rethrow(e);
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
		if (!(flags & SIFT_SUBXACT_CATCH_CANCEL) && sift_subxact_must_rethrow(e))
			sift_subxact_rethrow(e);
	}
	SIFT_PG_END_TRY_QUIET();
	return e;
}

void
sift_subxact_warn_free(ErrorData *e, const char *fmt, ...)
{
	va_list		args;
	char		msg[256];

	(void) sift_damage_caught(e);
	va_start(args, fmt);
	vsnprintf(msg, sizeof(msg), fmt, args);
	va_end(args);
	ereport(WARNING,
			(errmsg("%s", msg),
			 errdetail("%s: %s%s%s", unpack_sql_state(e->sqlerrcode), e->message,
					   e->detail != NULL ? ": " : "", e->detail != NULL ? e->detail : "")));
	FreeErrorData(e);
}
