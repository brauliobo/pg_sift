/*
 * agg/test_gucs.c - the sift.test_ settings that outlive the legacy aggregate engine, defined only in the testing build
 */
#include "postgres.h"

#include "miscadmin.h"
#include "storage/lock.h"
#include "core/visibility/visibility.h"
#include "core/test_guc.h"

#include "agg/test_gucs.h"

int			sift_search_chunk_sbs = 32;
int			sift_agg_par_min_rows = 80000;

#ifdef SIFT_TESTING
static bool test_agg_wait;
static int	test_item_gate;

void
sift_agg_test_wait(void)
{
	LOCKTAG		tag;

	if (!test_agg_wait)
		return;
	SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F7, 1, 2);
	(void) LockAcquire(&tag, ShareLock, false, false);
	LockRelease(&tag, ShareLock, false);
}

/* every participant of a parallel aggregate waits for the advisory lock of this number before each item, so that what runs meanwhile is after the open of all of them */
void
sift_agg_test_item_gate(void)
{
	sift_test_hold(test_item_gate);
}

static const SiftTestBoolGuc agg_bool_gucs[] = {
	{"sift.test_agg_wait", "Testing: a top-N scan waits, once its source is open and before it reads a unit, and an aggregate scan before it offers a part, for the advisory lock (20983, 1) to be free.", &test_agg_wait},
};

static const SiftTestIntGuc agg_int_gucs[] = {
	{"sift.test_item_gate", "Testing: the participants of a parallel aggregate wait for the advisory lock of this number before each item (0 = none).", &test_item_gate},
	{"sift.test_agg_par_min_rows", "Testing: rows below which an aggregate scan takes no workers (0 = the workers the settings allow, whatever they save).", &sift_agg_par_min_rows, 80000},
	{"sift.test_search_chunk_sbs", "Testing: superblocks of a chunk of a search scan.", &sift_search_chunk_sbs, 32, 1, 1024},
};

void
sift_agg_define_test_gucs(void)
{
	SIFT_TEST_REG_BOOLS(agg_bool_gucs);
	SIFT_TEST_REG_INTS(agg_int_gucs);
}
#endif
