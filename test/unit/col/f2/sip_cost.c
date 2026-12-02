/*
 * col/f2/sip_cost.c - unit tests for SBBF SIP small-span granule pruning,
 * multi-key GROUP BY spill costing, and join fanout scan costing.
 */
#include "postgres.h"

#include "agg/sip.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "test/common/check.h"

/* Stubs for agg/cost/price.c & agg/cost/cost.c symbols not exercised directly */
static Size test_hash_mem_limit = 512 * 1024;
double seq_page_cost = 1.0;
double random_page_cost = 4.0;
double cpu_tuple_cost = 0.01;
double cpu_operator_cost = 0.0025;
double parallel_setup_cost = 1000.0;
double parallel_tuple_cost = 0.1;
int effective_cache_size = 524288;
int max_parallel_workers_per_gather = 0;
int NBuffers = 8192;

Size
get_hash_memory_limit(void)
{
	return test_hash_mem_limit;
}

static void
test_sip_bloom_small_span_prunes(void)
{
	/* Insert 100 sparse keys (ndv > SIFT_SIP_EXACT_MAX = 64 -> Bloom mode, no exact list). */
	SiftSipFilter *sip = sift_sip_create(CurrentMemoryContext, SVEC_I64, 128, sift_sip_budget_bytes());
	SiftSipStats st = {0};
	int pruned = 0;

	for (int i = 0; i < 100; i++)
		sift_sip_insert_i64(sip, (int64) i * 1000);
	sift_sip_finalize(sip);

	SIFT_CHECK((sift_sip_flags(sip) & SIFT_SIP_FLAG_HAS_BLOOM) != 0);
	SIFT_CHECK((sift_sip_flags(sip) & SIFT_SIP_FLAG_HAS_EXACT) == 0);

	/* Granules spanning 16 absent keys strictly inside [min_key, max_key] must mostly prune via SBBF. */
	for (int g = 0; g < 80; g++)
	{
		int64 lo = (int64) g * 1000 + 200;
		int64 hi = lo + 15;

		if (!sift_sip_probe_granule(sip, lo, hi, &st))
			pruned++;
	}
	SIFT_CHECKF(pruned > 60, "expected >60 of 80 absent small-span granules pruned by SBBF, got %d", pruned);
	SIFT_CHECK(st.granules_pruned == (uint64) pruned);

	/* Zero false negatives: every granule containing an inserted key MUST pass. */
	for (int i = 0; i < 100; i++)
	{
		int64 k = (int64) i * 1000;

		SIFT_CHECKF(sift_sip_probe_granule(sip, k - 5, k + 5, NULL), "false negative for key %lld", (long long) k);
	}
	sift_sip_free(sip);
}

static void
test_multikey_spill_cost_nonzero(void)
{
	SiftAggSpec spec;
	double need1 = 0, need2 = 0, need3 = 0;
	Cost c1, c2, c3, c_fit;

	memset(&spec, 0, sizeof(spec));
	spec.naggs = 2;
	spec.nsets = 1;

	test_hash_mem_limit = 512 * 1024;
	spec.nkeys = 1;
	c1 = sift_agg_group_spill_cost(&spec, 50000.0, 200000.0, &need1);
	spec.nkeys = 2;
	c2 = sift_agg_group_spill_cost(&spec, 50000.0, 200000.0, &need2);
	spec.nkeys = 3;
	c3 = sift_agg_group_spill_cost(&spec, 50000.0, 200000.0, &need3);

	SIFT_CHECKF(c1 > 0.0, "single-key spill cost should be > 0, got %.2f", c1);
	SIFT_CHECKF(c2 > 0.0, "2-key spill cost should be > 0, got %.2f", c2);
	SIFT_CHECKF(c3 > 0.0, "3-key spill cost should be > 0, got %.2f", c3);
	SIFT_CHECKF(c3 >= c2, "3-key spill cost (%.2f) should be >= 2-key (%.2f)", c3, c2);

	/* When groups fit in memory, spill cost must remain 0. */
	test_hash_mem_limit = 64 * 1024 * 1024;
	spec.nkeys = 2;
	c_fit = sift_agg_group_spill_cost(&spec, 500.0, 200000.0, &need2);
	SIFT_CHECKF(c_fit == 0.0, "in-memory 2-key spill cost should be 0, got %.2f", c_fit);
}

static void
test_scan_cost_fanout(void)
{
	SiftAggCostIn in = {
		.open = 10.0,
		.qual_row = 0.0,
		.tuples = 100000.0,
		.rows = 100000.0,
		.pages = 1000.0,
		.f_prune = 1.0,
		.row_frac = 0.0,
		.groups = 100.0,
		.ncols_read = 2,
	};
	Cost s1 = 0, t1 = 0, s4 = 0, t4 = 0;

	/* Verify model.c directly responds to f_join > 1.0 and scan_cost scales with fanout. */
	SiftCostInputs ci1 = {.g_eff = 13.0, .b_dec = 1600000.0, .b_io = 1600000.0, .n_groups = 100.0, .f_join = 1.0, .r_bw_cpu = SIFT_COST_R_BW_CPU};
	SiftCostInputs ci4 = ci1;

	ci4.f_join = 4.0;
	sift_agg_estimate_cost(&ci1, 1.0, false, false, 10.0, 0, &s1, &t1);
	sift_agg_estimate_cost(&ci4, 1.0, false, false, 10.0, 0, &s4, &t4);
	SIFT_CHECKF(t4 > t1, "4x join fanout total cost (%.2f) must exceed 1x (%.2f)", t4, t1);
	(void) in;
}

int
main(void)
{
	sift_cpu_init();
	sift_aggkern_init();
	test_sip_bloom_small_span_prunes();
	test_multikey_spill_cost_nonzero();
	test_scan_cost_fanout();
	return sift_check_summary();
}
