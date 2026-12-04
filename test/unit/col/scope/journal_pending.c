/*
 * test/unit/col/scope/journal_pending.c - the journals a CREATE INDEX CONCURRENTLY of a scope index made empty (col/scope/make.c) stay pending while the context of the command lives: a
 * subtransaction that aborts forgets the ones it made, one that commits hands them to its parent, and the end of the command (the reset of its context) takes them off the list.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/scope/make.c"

static SubTransactionId cur_sub = 1;

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return cur_sub;
}

static void
test_pending_subxact_and_reset(void)
{
	static char portal;

	PortalContext = (MemoryContext) &portal;
	cur_sub = 2;
	journal_pending_add(100);
	SIFT_CHECKF(sift_scope_journal_pending(100), "a journal made in subtransaction 2 is pending");
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 2, 1, NULL);
	SIFT_CHECKF(!sift_scope_journal_pending(100), "the abort of subtransaction 2 forgets its journal");

	cur_sub = 3;
	journal_pending_add(101);
	journal_subxact(SUBXACT_EVENT_COMMIT_SUB, 3, 1, NULL);
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 3, 1, NULL);
	SIFT_CHECKF(sift_scope_journal_pending(101), "a journal handed to the parent outlives a later abort of the committed subtransaction");
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 1, 0, NULL);
	SIFT_CHECKF(!sift_scope_journal_pending(101), "the abort of the parent forgets the journal it was handed");

	cur_sub = 1;
	journal_pending_add(102);
	SIFT_CHECKF(sift_scope_journal_pending(102), "a journal of the top transaction is pending");
	pgshim_reset();
	SIFT_CHECKF(dlist_is_empty(&pending) && !sift_scope_journal_pending(102), "the end of the command empties the list");
	PortalContext = NULL;
}

int
main(void)
{
	test_pending_subxact_and_reset();
	return sift_check_summary();
}
