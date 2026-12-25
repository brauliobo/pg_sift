/*
 * test/unit/core/f1/dirpart_error_cleanup.c - the partitions a directory mutator edits (core/f1/dirpart.c) are its own for the length of its call: sift_dir_part_replace finds them
 * while it runs, and none once it returns or raises, so no pointer to the stack of an update that failed is left for the next one.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "col/f1/store_src.h"
#include "core/f1/dirpart.h"

extern SiftDirParts *sift_rs_dirpart_get_cur(void);

void *
sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range)
{
	(void) s;
	(void) range;
	pgshim_unreached("sift_f1_open_reader");
}

static SiftDirParts *seen;

static void
mutator(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	seen = sift_rs_dirpart_get_cur();
	if (*(bool *) arg)
		ereport(ERROR, (errmsg("the mutator fails")));
}

static void
update(void *arg)
{
	SiftDirParts parts = {0};
	SiftDirChange chg = {.fn = mutator,.arg = arg};

	seen = NULL;
	sift_dirpart_mutate(&parts, &chg, NULL, NULL, NULL);
	SIFT_CHECKF(seen == &parts, "the mutator edits the partitions of its update");
	sift_dirpart_leave(&parts);
}

int
main(void)
{
	bool		fails = false;

	pgshim_error_hook = pgtry_throw;
	SIFT_CHECK(pgshim_try(update, &fails));
	SIFT_CHECKF(sift_rs_dirpart_get_cur() == NULL, "no partitions in hand after the mutator returned");
	fails = true;
	SIFT_CHECKF(!pgshim_try(update, &fails), "the update raises");
	SIFT_CHECKF(seen != NULL && sift_rs_dirpart_get_cur() == NULL, "no partitions in hand after the mutator raised");
	pgshim_error_hook = NULL;
	return sift_check_summary();
}
