/*
 * agg/ht/spill_limit.c - buf_fit huge allocation in agg/ht/spill.c.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/ht/spill.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
test_buf_fit_huge(void)
{
	SiftRecBuf	b = {0};

	buf_fit(&b, (uint32) MaxAllocSize + 8);
	SIFT_CHECK(b.p != NULL && b.cap >= (uint32) MaxAllocSize + 8);
	pfree(b.p);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_buf_fit_huge();
	return sift_check_summary();
}
