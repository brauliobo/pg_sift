/*
 * test/unit/table/f2/chain_cache_big.c - the index of a log of the chain cache (table/f2/chain_cache.c) by row holds the records of a chain of pending deletes that decodes past one palloc
 * (more than 2^27 records need 2^28 bucket heads of 4 bytes, 1 GB).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "table/f2/chain_cache.c"

#define RECS	((1 << 27) + 1)

static void
reserve(void *arg)
{
	index_reserve(arg, 0, RECS);
}

static void
check_versions(void)
{
	SiftColDeltaLog log = {0};

	for (int i = 0; i < 256; i++)
		cd_add(&log, &(SiftColDeltaEntryHdr) {.tid_off = i % 97 + 1});
	for (int i = 0; i < log.n; i++)
		SIFT_CHECKF(sift_col_delta_log_prev(&log, i) == (i < 97 ? -1 : i - 97), "previous version of record %d", i);
	for (int i = log.n - 97; i < log.n; i++)
		SIFT_CHECKF(sift_col_delta_log_newest(&log, i % 97 + 1) == i, "latest version at record %d", i);
	SIFT_CHECKF(sift_col_delta_log_newest(&log, 98) == -1, "missing row");
}

int
main(void)
{
	RowIndex	ix = {0};
	bool		reserved = pgshim_try(reserve, &ix);

	SIFT_CHECKF(reserved, "the index of %d records is reserved: %s", RECS, pgshim_errmsg);
	SIFT_CHECKF(ix.mask + 1 >= RECS, "bucket count covers every record");
	pgshim_reset();
	check_versions();
	pgshim_reset();
	return sift_check_summary();
}
