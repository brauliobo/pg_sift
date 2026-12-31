/*
 * agg/order/bsort.c - unit tests for SiftBlockSort (parallel raw sort, external spill & k-way
 * merge, bounded Top-K pruning, and skip/rescan/mark/restore cursor operations).
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/ffi.h"
#include "core/cachebudget.h"
#include "test/common/pgshim.h"
#include "test/common/trapshim.h"
#include "test/common/check.h"

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	(void) name;
	return parent;
}

typedef struct TestRec
{
	uint64		key;
	uint64		val;
} TestRec;

static int
cmp_rec(const uint8 *a, uint32 alen, uint64 ak0, const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	TestRec		ra,
				rb;

	(void) alen;
	(void) blen;
	(void) arg;
	if (ak0 != bk0)
		return ak0 < bk0 ? -1 : 1;
	memcpy(&ra, a, sizeof(ra));
	memcpy(&rb, b, sizeof(rb));
	return ra.val < rb.val ? -1 : (ra.val > rb.val ? 1 : 0);
}

static void
verify_sorted_inmem(const uint32 N)
{
	SiftBlockSort *s = sift_bsort_begin_raw(CurrentMemoryContext, 16u << 20, -1, false, true, cmp_rec, NULL);
	const uint8 *raw;
	uint32		len;
	TestRec		prev = {0, 0};
	uint32		got = 0;

	for (uint32 i = 0; i < N; i++)
	{
		const uint64 k = ((uint64) i * UINT64CONST(2654435761)) & 0xFFFFFu;
		const TestRec r = {.key = k,.val = i};

		sift_bsort_put_raw(s, k, &r, sizeof(r));
	}
	sift_bsort_finish(s);
	SIFT_CHECK(!sift_bsort_spilled(s));
	SIFT_CHECK(sift_bsort_nrows(s) == N);
	while (sift_bsort_next_raw(s, &raw, &len))
	{
		TestRec		r;

		SIFT_CHECK(len == sizeof(r));
		memcpy(&r, raw, sizeof(r));
		if (got > 0)
			SIFT_CHECK(r.key > prev.key || (r.key == prev.key && r.val >= prev.val));
		prev = r;
		got++;
	}
	SIFT_CHECK(got == N);
	sift_bsort_end(s);
}

/* Under worker-pool contention (0 or 1 helper granted out of 3), all slices must still be sorted */
static void
test_worker_pool_contention(void)
{
	/* 0 helpers granted: leader must dynamically claim and sort every slice */
	sift_test_threads_left = 0;
	verify_sorted_inmem(20000);

	/* 1 helper granted: leader and the single helper must claim and sort all slices */
	sift_test_threads_left = 1;
	verify_sorted_inmem(20000);

	sift_test_threads_left = -1;
}

static void
test_parallel_inmem(void)
{
	verify_sorted_inmem(20000);
}

static void
test_external_spill_merge(void)
{
	const uint32 N = 30000;
	/* Tight 64 KB budget forces multiple external runs and k-way merge */
	SiftBlockSort *s = sift_bsort_begin_raw(CurrentMemoryContext, 64u << 10, -1, false, true, cmp_rec, NULL);
	const uint8 *raw;
	uint32		len;
	uint64		prev = 0;
	uint32		got = 0;

	for (uint32 i = 0; i < N; i++)
	{
		const uint64 k = ((uint64) (N - i) * UINT64CONST(11400714819323198485)) >> 32;
		const TestRec r = {.key = k,.val = i};

		sift_bsort_put_raw(s, k, &r, sizeof(r));
	}
	sift_bsort_finish(s);
	SIFT_CHECK(sift_bsort_spilled(s));
	SIFT_CHECK(sift_bsort_spilled_bytes(s) > 0);
	SIFT_CHECK(sift_bsort_nrows(s) == N);
	while (sift_bsort_next_raw(s, &raw, &len))
	{
		TestRec		r;

		memcpy(&r, raw, sizeof(r));
		if (got > 0)
			SIFT_CHECK(r.key >= prev);
		prev = r.key;
		got++;
	}
	SIFT_CHECK(got == N);
	sift_bsort_end(s);
}

static void
test_bounded_topk_and_cursor(void)
{
	const uint32 N = 15000;
	const uint32 K = 200;
	SiftBlockSort *s = sift_bsort_begin_raw(CurrentMemoryContext, 64u << 10, K, true, true, cmp_rec, NULL);
	const uint8 *raw;
	uint32		len;
	uint32		got = 0;
	TestRec		r;

	for (uint32 i = 0; i < N; i++)
	{
		const uint64 k = (N - 1 - i);
		const TestRec rec = {.key = k,.val = k * 3};

		sift_bsort_put_raw(s, k, &rec, sizeof(rec));
	}
	sift_bsort_finish(s);
	while (sift_bsort_next_raw(s, &raw, &len))
	{
		memcpy(&r, raw, sizeof(r));
		SIFT_CHECK(r.key == got);
		got++;
	}
	SIFT_CHECK(got == K);

	/* Rescan, skip, mark, and restore */
	sift_bsort_rescan(s);
	SIFT_CHECK(sift_bsort_skip(s, 50));
	SIFT_CHECK(sift_bsort_next_raw(s, &raw, &len));
	memcpy(&r, raw, sizeof(r));
	SIFT_CHECK(r.key == 50);
	sift_bsort_mark(s);
	SIFT_CHECK(sift_bsort_skip(s, 20));
	SIFT_CHECK(sift_bsort_next_raw(s, &raw, &len));
	memcpy(&r, raw, sizeof(r));
	SIFT_CHECK(r.key == 71);
	sift_bsort_restore(s);
	SIFT_CHECK(sift_bsort_next_raw(s, &raw, &len));
	memcpy(&r, raw, sizeof(r));
	SIFT_CHECK(r.key == 51);
	sift_bsort_end(s);
}

int
main(void)
{
	pgshim_xact_begin();
	/* Run contention test first before helper threads are spawned */
	test_worker_pool_contention();
	test_parallel_inmem();
	test_external_spill_merge();
	test_bounded_topk_and_cursor();
	pgshim_xact_end();
	return sift_check_summary();
}
