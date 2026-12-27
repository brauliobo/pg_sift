/*
 * test/unit/col/f2/pred_in_hash.c - verifies that sift_f2_in_i64() uses the O(1) hash table
 * (ps->slots) for nvals > SIFT_F2_MAX_RANGES (e.g. 5000 and 107000 values) instead of binary search,
 * while sift_f2_pred_i64_set() retains the sorted array for zone/range checks; also verifies
 * scattered IN granule hit probability and random_page_cost spillover.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/pred/ffi.h"

static inline SiftScanCost
sift_scan_cost(const SiftScanCostIn *in)
{
	SiftScanCost out;

	sift_scan_cost_of(in, &out);
	return out;
}

static void
test_in_i64_hash_scale(int nvals)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "pred_in_hash", ALLOCSET_DEFAULT_SIZES);
	SiftPredSet *ps = sift_f2_pred_sets_alloc(cx, 1, 4 * 1024 * 1024);
	SiftColValue *vals = MemoryContextAllocZero(cx, (Size) nvals * sizeof(SiftColValue));
	SiftColPred p = {0};
	uint32		nsorted = 0;
	const int64 *sorted;

	for (int i = 0; i < nvals; i++)
	{
		/* Include duplicates, zero, negatives, and sparse large keys */
		if (i == 0)
			vals[i].v.i = 0;
		else if (i % 97 == 0)
			vals[i].v.i = -((int64) i * 13);
		else if (i % 101 == 0)
			vals[i].v.i = vals[i - 1].v.i;
		else
			vals[i].v.i = (int64) i * 3 + 1;
	}
	p.op = SIFT_COLOP_IN;
	p.nvals = nvals;
	p.vals = vals;

	/* First probe builds the O(1) hash table, NOT the sorted binary-search array */
	SIFT_CHECK(sift_f2_in_i64(ps, &p, 0));
	SIFT_CHECK(ps->built);
	SIFT_CHECK(ps->slots != NULL);
	SIFT_CHECK(ps->ivals == NULL);

	/* Verify hits and misses across the full range */
	for (int i = 0; i < nvals; i++)
		SIFT_CHECK(sift_f2_in_i64(ps, &p, vals[i].v.i));
	for (int i = 0; i < 2000; i++)
	{
		int64		miss = (int64) i * 3 + 2;

		SIFT_CHECK(!sift_f2_in_i64(ps, &p, miss));
	}
	SIFT_CHECK(!sift_f2_in_i64(ps, &p, PG_INT64_MIN));
	SIFT_CHECK(!sift_f2_in_i64(ps, &p, PG_INT64_MAX));

	/* Sorted set for zone/range checks still works independently */
	sorted = sift_f2_pred_i64_set(ps, &p, &nsorted);
	SIFT_CHECK(sorted != NULL);
	SIFT_CHECK(nsorted > 0 && nsorted <= (uint32) nvals);
	for (uint32 i = 1; i < nsorted; i++)
		SIFT_CHECK(sorted[i - 1] < sorted[i]);

	MemoryContextDelete(cx);
}

static void
test_shared_predicate_bytes(void)
{
	SiftColValue vals[1024] = {0};
	SiftColPred p = {.op = SIFT_COLOP_IN,.nvals = lengthof(vals),.vals = vals};
	SiftPredSet *sets = sift_f2_pred_sets_alloc(CurrentMemoryContext, 3, 256);
	uint32		n;

	for (int i = 0; i < lengthof(vals); i++)
		vals[i].v.i = i % 16;
	SIFT_CHECK(sift_f2_in_i64(sets, &p, 7));
	SIFT_CHECK(sets->mask == 31);
	SIFT_CHECK(sift_f2_pred_i64_set(sets + 1, &p, &n) && n == 16);
	SIFT_CHECK(sift_f2_in_i64(sets + 1, &p, 7));
	SIFT_CHECK(!sift_f2_in_i64(sets + 1, &p, 17));
	SIFT_CHECK(!sets[1].slots && !*sets->remaining);
	SIFT_CHECK(sift_f2_in_i64(sets + 2, &p, 7));
	SIFT_CHECK(!sets[2].slots);
}

static void
test_cost_model_scattered_and_buffers(void)
{
	SiftScanCostIn base = {
		.seq_page_cost = 1.0,
		.random_page_cost = 4.0,
		.shared_buffers = 1000.0,
		.cpu_operator_cost = 0.0025,
		.cpu_index_tuple_cost = 0.005,
		.block_size = 8192.0,
		.total_rows = 10000000.0,
		.total_bytes = 500000000.0,
		.total_granules = 1221.0,
		.parts_surv = 10.0,
		.f_prune = 0.5,
		.sel = 0.01,
		.filt_ops = 2.0,
		.n_rest = 2,
		.filt_share = 0.25,
		.rest_share = 0.25,
		.sel_lead = 0.01,
		.io_reuse = 1.0,
		.index_only = false,
		.rescan = false,
	};
	SiftScanCostIn big_buf = base;
	SiftScanCost c_spill, c_fit;

	/* Scattered IN granule hit probability: 1 - (1 - sel)^granule_rows */
	SIFT_CHECK(sift_scattered_in_hit(0.0) == 0.0);
	SIFT_CHECK(sift_scattered_in_hit(0.001) > 0.999);
	SIFT_CHECK(sift_scattered_in_hit(1e-5) > 0.07 && sift_scattered_in_hit(1e-5) < 0.09);

	/* Touched pages exceeding shared_buffers must pay random_page_cost for excess pages */
	big_buf.shared_buffers = 1000000.0;
	c_spill = sift_scan_cost(&base);
	c_fit = sift_scan_cost(&big_buf);
	{
		const double excess_pages = (c_spill.bytes_read / base.block_size) - base.shared_buffers;
		const double expected_delta = excess_pages * (base.random_page_cost - base.seq_page_cost);

		SIFT_CHECK(excess_pages > 1000.0);
		SIFT_CHECK(fabs((c_spill.total - c_fit.total) - expected_delta) < 1e-6);
	}
}

int
main(void)
{
	pgshim_reset();
	test_shared_predicate_bytes();
	test_in_i64_hash_scale(17);
	test_in_i64_hash_scale(5000);
	test_in_i64_hash_scale(107000);
	test_cost_model_scattered_and_buffers();
	return 0;
}
