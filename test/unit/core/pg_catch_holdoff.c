/*
 * test/unit/core/pg_catch_holdoff.c - SIFT_PG_TRY_QUIET of core/sift.h: a catch that swallows an error raised with interrupts held gives back the holdoff and the memory context of the
 * try, which errfinish() zeroed and left where the error was raised; a plain PG_CATCH leaves the holdoff at zero, which the caller's RESUME_INTERRUPTS() would wrap.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/sift.h"

static MemoryContext raised_in;

static void
quiet(void *arg)
{
	bool	   *caught = arg;
	MemoryContext outer = CurrentMemoryContext;

	SIFT_PG_TRY_QUIET();
	{
		HOLD_INTERRUPTS();
		MemoryContextSwitchTo(raised_in);
		ereport(ERROR, (errmsg("raised with interrupts held")));
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		*caught = true;
	}
	SIFT_PG_END_TRY_QUIET();
	SIFT_CHECKF(CurrentMemoryContext == outer, "the catch switches back to the context of the try");
}

static void
plain(void *arg)
{
	bool	   *caught = arg;

	PG_TRY();
	{
		HOLD_INTERRUPTS();
		ereport(ERROR, (errmsg("raised with interrupts held")));
	}
	PG_CATCH();
	{
		FlushErrorState();
		*caught = true;
	}
	PG_END_TRY();
}

int
main(void)
{
	bool		caught = false;

	raised_in = (MemoryContext) &caught;
	pgshim_error_hook = pgtry_throw;
	InterruptHoldoffCount = 2;
	SIFT_CHECK(pgshim_try(quiet, &caught));
	SIFT_CHECKF(caught && InterruptHoldoffCount == 2, "the quiet catch gives back the holdoff of the try (%u)", InterruptHoldoffCount);
	caught = false;
	SIFT_CHECK(pgshim_try(plain, &caught));
	SIFT_CHECKF(caught && InterruptHoldoffCount == 0, "a plain catch leaves the holdoff errfinish() zeroed (%u)", InterruptHoldoffCount);
	pgshim_error_hook = NULL;
	return sift_check_summary();
}
