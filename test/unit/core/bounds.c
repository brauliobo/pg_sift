#include "postgres.h"

#include "core/cachebudget.h"
#include "test/common/check.h"

static inline SiftBoundValue
sift_bound_align(SiftBoundValue input, SiftBoundValue alignment)
{
	return sift_bound_mul(sift_bound_ceil_div(input, alignment), alignment);
}


static void
expect(SiftBoundValue result, uint64 value)
{
	SIFT_CHECK(result.known && result.value == value);
}

int
main(void)
{
	SiftBoundValue top = sift_bound_value(UINT64_MAX);
	SiftBoundValue zero = sift_bound_value(0);
	SiftBoundValue one = sift_bound_value(1);
	SiftBoundValue two = sift_bound_value(2);
	SiftBoundValue missing = sift_bound_unknown();

	SIFT_CHECK(sift_resource_id(scope_cic_fold, payload_loads, granules) == SIFT_RESOURCE_scope_cic_fold_payload_loads);
	SIFT_CHECK(sift_resource_id(agg_group_hash_admit, grant_bytes, bytes) == SIFT_RESOURCE_agg_group_hash_admit_grant_bytes);
	SIFT_CHECK(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens) == SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens);
	SIFT_CHECK(sift_resource_id(bm25_merge_step_select, candidate_visits, segments) == SIFT_RESOURCE_bm25_merge_step_select_candidate_visits);

	for (uint64 n = 0; n <= 256; n++)
		for (uint64 d = 2; d <= 16; d++)
		{
			SiftBoundValue a = sift_bound_value(n);
			SiftBoundValue b = sift_bound_value(d);
			uint64		depth = 0;

			for (uint64 span = 1; span < n; span *= d)
				depth++;
			expect(sift_bound_ceil_log(a, b), depth);
			expect(sift_bound_ceil_div(a, b), (n + d - 1) / d);
			expect(sift_bound_align(a, b), (n + d - 1) / d * d);
			expect(sift_bound_floor_div(a, b), n / d);
			expect(sift_bound_add(a, b), n + d);
			expect(sift_bound_mul(a, b), n * d);
			expect(sift_bound_max(a, b), Max(n, d));
			expect(sift_bound_min(a, b), Min(n, d));
			SIFT_CHECK(sift_bound_sub(a, b).known == (n >= d));
		}
	expect(sift_bound_ceil_div(top, two), UINT64_C(1) << 63);
	expect(sift_bound_ceil_log(top, two), 64);
	expect(sift_bound_align(top, one), UINT64_MAX);
	expect(sift_bound_if_positive(zero, missing), 0);
	SIFT_CHECK(!sift_bound_if_positive(missing, zero).known);
	SIFT_CHECK(!sift_bound_min(missing, zero).known);
	SIFT_CHECK(!sift_bound_align(top, two).known);
	SIFT_CHECK(!sift_bound_mul(top, two).known);
	SIFT_CHECK(!sift_bound_add(top, one).known);
	SIFT_CHECK(!sift_bound_ceil_div(one, zero).known);
	SIFT_CHECK(!sift_bound_ceil_log(top, one).known);
	SIFT_CHECK(!sift_bound_floor_div(zero, zero).known);
	puts("bounds: checked integers and 3855 rounding cases passed");
	return 0;
}
