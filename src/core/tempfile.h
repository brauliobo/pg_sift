/*
 * core/tempfile.h - the close of a temporary BufFile that a cleanup can run twice. BufFileClose flushes the dirty tail and can raise (ENOSPC,
 * temp_file_limit): the pointer is cleared before the close so a cleanup that follows never closes it again, and an error unwind takes the raised
 * error first so a close that raises again neither replaces it nor skips the rest of the cleanup. Once the transaction aborts, its resource owner
 * closes the files: a memory context callback of the abort runs before it (the portals) or after it (a subtransaction) and leaves them to it.
 *   PG_TRY(); { ...; sift_buffile_close(&f); } PG_CATCH(); { ErrorData *e = sift_error_take(cx); sift_buffile_close_unwind(&f); ...; sift_error_rethrow(e); } PG_END_TRY();
 */
#ifndef SIFT_CORE_TEMPFILE_H
#define SIFT_CORE_TEMPFILE_H

#include "core/errctx.h"
#include "core/sift.h"
#include "access/xact.h"
#include "storage/ipc.h"

static inline void
sift_buffile_close(BufFile *volatile *f)
{
	BufFile    *bf = *f;

	*f = NULL;
	if (bf != NULL && IsTransactionState() && !proc_exit_inprogress)
		BufFileClose(bf);
}

/* In a PG_CATCH: the raised error copied into cx (the context of the caller, not the one the error was raised in) and flushed */
static inline ErrorData *
sift_error_take(MemoryContext cx)
{
	ErrorData  *e;

	MemoryContextSwitchTo(cx);
	e = CopyErrorData();
	FlushErrorState();
	return e;
}

/* After sift_error_take: an error of the close is dropped, the BufFile left to the resource owner */
static inline void
sift_buffile_close_unwind(BufFile *volatile *f)
{
	SIFT_PG_TRY_QUIET();
	{
		sift_buffile_close(f);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

#endif							/* SIFT_CORE_TEMPFILE_H */
