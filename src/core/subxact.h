/*
 * core/subxact.h - run a callback inside an internal subtransaction, safely restoring CurrentMemoryContext, CurrentResourceOwner, and InterruptHoldoffCount, and never swallowing query
 * cancels or shutdown requests unless explicitly requested by a test.
 */
#ifndef SIFT_CORE_SUBXACT_H
#define SIFT_CORE_SUBXACT_H

#include "utils/elog.h"
#include "utils/memutils.h"

typedef void (*SiftSubxactFn) (void *arg);

enum
{
	SIFT_SUBXACT_ROLLBACK = 1 << 0,		/* roll back even on normal return (e.g. decoder tests) */
	SIFT_SUBXACT_CATCH_CANCEL = 1 << 1,	/* test-only: return cancel ErrorData instead of rethrowing */
};

extern ErrorData *sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags);

#endif							/* SIFT_CORE_SUBXACT_H */
