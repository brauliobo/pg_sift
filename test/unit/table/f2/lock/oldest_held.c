/*
 * test/unit/table/f2/lock/oldest_held.c - a full stripe reuses the entry of its oldest committed update only when no transaction holds the row (table/f2/lock/lock.c): an entry whose
 * holders are all in its MultiXactId is held as much as one with holders of its own, and is not the one given up (R2-B4-05).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

#include "table/f2/lock/lock.c"

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

static SiftRowLockEntry
committed(uint64 fxid, uint16 nholders, MultiXactId overflow)
{
	return (SiftRowLockEntry) {.flags = SIFT_ROWLOCK_COMMITTED_UPD,.nholders = nholders,.overflow_mxid = overflow,.updater_fxid = FullTransactionIdFromU64(fxid)};
}

int
main(void)
{
	SiftRowLockEntry entries[] = {committed(10, 0, 7), committed(20, 1, InvalidMultiXactId), committed(30, 0, InvalidMultiXactId), committed(40, 0, InvalidMultiXactId)};
	SiftRowLockEntry *oldest = NULL;

	for (int i = 0; i < (int) lengthof(entries); i++)
		(void) track_oldest_committed(&entries[i], &oldest);
	SIFT_CHECKF(oldest == &entries[2], "the oldest unheld committed update is entry %d, want 2", oldest == NULL ? -1 : (int) (oldest - entries));
	return sift_check_summary();
}
