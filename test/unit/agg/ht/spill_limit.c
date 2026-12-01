/*
 * agg/ht/spill_limit.c - buf_fit huge allocation and sort_bytes MaxAllocSize guard in agg/ht/spill.c.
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

typedef struct SortBytesArg
{
	SiftRecBuf *b;
	const uint8 *src;
} SortBytesArg;

static void
call_sort_bytes(void *arg)
{
	SortBytesArg *a = arg;

	(void) sort_bytes(a->b, NULL, 0, a->src, (uint32) MaxAllocSize);
}

static void
test_sort_bytes_guard(void)
{
	SiftRecBuf	b = {0};
	uint8	   *src = MemoryContextAllocHuge(CurrentMemoryContext, MaxAllocSize);
	SortBytesArg a = {&b, src};

	SIFT_CHECK(!pgshim_try(call_sort_bytes, &a));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	SIFT_CHECK(b.p == NULL);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_buf_fit_huge();
	test_sort_bytes_guard();
	return sift_check_summary();
}
