/*
 * agg/two/hash.c - TwoHash spine row/bucket ceiling tests: repalloc_huge past 1 GiB and pg_nextpower2_64 past 2^30.
 */
#include "postgres.h"

#include "agg/two/hash.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int			work_mem = 4096;
const TupleTableSlotOps TTSOpsMinimalTuple;
const TupleTableSlotOps TTSOpsVirtual;

Size
add_size(Size a, Size b)
{
	Size		n;

	SIFT_CHECK(!__builtin_add_overflow(a, b, &n));
	return n;
}

static void
build_past_2p30(void *arg)
{
	build_buckets(arg);
}

static void
test_build_buckets_past_2p30_terminates(void)
{
	TwoHash		h = {.nrows = ((int64) 1 << 30) + 1,.rows_cx = CurrentMemoryContext};

	SIFT_CHECK(!pgshim_try(build_past_2p30, &h));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY && h.mask == (UINT64CONST(1) << 32) - 1);
	pgshim_reset();
}

static void
grow_and_build(void *arg)
{
	TwoHash    *h = arg;
	int64		cap = (int64) 1 << 24;
	const int64 count = cap + 1;

	h->row = MemoryContextAllocHuge(h->rows_cx, (Size) cap * sizeof(HashRow));
	h->row = repalloc_huge(h->row, (Size) (cap * 2) * sizeof(HashRow));
	for (int64 i = 0; i < count; i++)
		h->row[i] = (HashRow) {.hash = (uint32) i};
	h->nrows = count;
	build_buckets(h);
}

static void
test_huge_rows_and_nextpower2_64(void)
{
	TwoHash		h = {.rows_cx = CurrentMemoryContext};
	const int64 last = ((int64) 1 << 24);

	SIFT_CHECKF(pgshim_try(grow_and_build, &h), "TwoHash huge alloc/buckets failed: %s", pgshim_errmsg);
	SIFT_CHECK(h.mask == (UINT64CONST(1) << 26) - 1);
	SIFT_CHECK(h.bucket[last & h.mask] == last);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_build_buckets_past_2p30_terminates();
	test_huge_rows_and_nextpower2_64();
	return sift_check_summary();
}
