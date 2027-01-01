/*
 * test/unit/core/f1/dirpart_error_cleanup.c - the partitions a directory mutator edits are its own for the length of its call: sift_dir_part_replace adds to them
 * while it runs, and to none once it returns or raises, so no pointer to the stack of an update that failed is left for the next one.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "col/f1/ffi.h"
#include "core/f1/lane.h"
#include "core/f1/page.h"

void *
sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range)
{
	(void) s;
	(void) range;
	pgshim_unreached("sift_f1_open_reader");
}

static SiftDirParts parts;

static void
add_partition(void)
{
	SiftSegEntry entry = {.gen = 7};

	sift_dir_part_replace(NULL, 0, &entry, 1, NULL);
}

static void
mutator(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	add_partition();
	if (*(bool *) arg)
		ereport(ERROR, (errmsg("the mutator fails")));
}

static void
update(void *arg)
{
	SiftDirChange chg = {.fn = mutator,.arg = arg};

	sift_dirpart_mutate(&parts, &chg, NULL, NULL, NULL);
}

int
main(void)
{
	bool		fails = false;

	pgshim_error_hook = pgtry_throw;
	SIFT_CHECK(pgshim_try(update, &fails));
	SIFT_CHECKF(parts.n == 1, "the mutator edits the partitions of its update");
	add_partition();
	SIFT_CHECKF(parts.n == 1, "no partitions in hand after the mutator returned");
	fails = true;
	SIFT_CHECKF(!pgshim_try(update, &fails), "the update raises");
	SIFT_CHECKF(parts.n == 2, "the mutator that raises edited them too");
	add_partition();
	SIFT_CHECKF(parts.n == 2, "no partitions in hand after the mutator raised");
	sift_dirpart_leave(&parts);
	pgshim_error_hook = NULL;
	return sift_check_summary();
}
