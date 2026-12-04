/*
 * Unit tests for 3-tier inline AggAcc distinct (agg/distinct/tiered.c) and SiftFusedDistinct
 * (agg/distinct/fused.c): Tier 0..3 transitions, negative ints, INT64_MIN/MAX, NaN flag,
 * budget exhaustion rollback, and fused multi-arm bitmask merging & radix bucket dedup.
 */
#include "postgres.h"

#include <limits.h>
#include <signal.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/distinct/tiered.c"
#include "agg/distinct/fused.c"

volatile sig_atomic_t InterruptPending = false;

static void
collect_emit(void *arg, uint64 val)
{
	uint64	   *sum = arg;

	*sum += val;
}

static void
test_tiered_inline_and_transitions(void)
{
	AggAcc		acc = {0};
	SiftTieredSet *ts = NULL;
	SiftDu64G  *gflat = NULL;
	const uint64 budget = 16 * 1024 * 1024;

	/* Tier 0: 1..3 values including 0 and negative int64 with zero heap allocation */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, 0));
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, (uint64) -42));
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, (uint64) INT64_MAX));
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, 0));
	SIFT_CHECK(ts == NULL && gflat == NULL);
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_INLINE);

	sift_tiered_add_nan(&acc);
	SIFT_CHECK(sift_tiered_has_nan(&acc));

	/* 4th value promotes to Tier 1 (slab 8-slot) */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, 7));
	SIFT_CHECK(ts != NULL && gflat == NULL);
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_SLAB);

	/* Grow Tier 1 up to 32 values */
	for (int i = 1; i <= 28; i++)
		SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, (uint64) (100 + i)));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_SLAB);
	SIFT_CHECK(gflat == NULL);

	/* 33rd value with large span (INT64_MAX - (-42)) promotes to Tier 3 SiftDu64G */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 0, 999));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_SPILLABLE);
	SIFT_CHECK(gflat != NULL);

	sift_tiered_finalize(&acc);
	SIFT_CHECK(acc.v0 == 0 && acc.aux == 1);
	sift_tiered_free(ts);
	sift_du64g_free(gflat);
}

static void
test_tiered_dense_bitset_and_expand(void)
{
	AggAcc		acc = {0};
	SiftTieredSet *ts = NULL;
	SiftDu64G  *gflat = NULL;
	const uint64 budget = 16 * 1024 * 1024;
	uint64		sum = 0;

	/* Negative and positive compact range [-20, 29] (50 values) */
	for (int64 v = -20; v < 20; v++)
		SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 1, (uint64) v));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_BITSET);
	SIFT_CHECK(gflat == NULL);

	/* Backward shift: -50 */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 1, (uint64) -50));
	/* Forward expansion: +600 */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 1, 600));
	/* Duplicates */
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 1, (uint64) -50));
	SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 1, 600));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_BITSET);

	/* Drain and check exact sum */
	sift_tiered_drain_acc(ts, &acc, collect_emit, &sum);
	SIFT_CHECK(acc.n == 0 && acc.v0 == 0 && acc.aux == 0);
	/* Sum of [-20..19] = -20; plus -50 + 600 = 530 */
	SIFT_CHECK((int64) sum == 530);

	/* Test finalize count on Tier 2 */
	acc = (AggAcc) {0};
	for (int64 v = 0; v < 100; v++)
		SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, budget, &ts, &gflat, &acc, 2, (uint64) v));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_BITSET);
	sift_tiered_finalize(&acc);
	SIFT_CHECK(acc.v0 == 100 && acc.aux == 0);

	sift_tiered_free(ts);
}

static void
test_tiered_budget_exhaustion_preserves_state(void)
{
	AggAcc		acc = {0};
	SiftTieredSet *ts = NULL;
	SiftDu64G  *gflat = NULL;
	uint64		sum = 0;

	/* Budget enough for 3 Tier 1 pool chunks (~12.5KB), not enough for Tier 3 SiftDu64G */
	for (int i = 0; i < 32; i++)
		SIFT_CHECK(sift_tiered_add(CurrentMemoryContext, 13000, &ts, &gflat, &acc, 0, (uint64) i * 100000));
	/* 33rd value tries to create SiftDu64G -> fails cleanly, acc intact in TIER_SLAB */
	SIFT_CHECK(!sift_tiered_add(CurrentMemoryContext, 13000, &ts, &gflat, &acc, 0, (uint64) 99999999));
	SIFT_CHECK(sift_tiered_tag(&acc) == SIFT_TIER_SLAB);

	sift_tiered_drain_acc(ts, &acc, collect_emit, &sum);
	SIFT_CHECK(sum == (uint64) 31 * 32 / 2 * 100000);
	sift_tiered_free(ts);
	if (gflat != NULL)
		sift_du64g_free(gflat);
}

/* a drained slot keeps its NaN: draining it again (a spill that flushes the slot twice) emits nothing and leaves aux as it is */
static void
test_tiered_drain_twice_keeps_nan(void)
{
	AggAcc		acc = {0};
	uint64		sum = 0;

	SIFT_CHECK(sift_tiered_try_inline(&acc, 7));
	sift_tiered_add_nan(&acc);
	sift_tiered_drain_acc(NULL, &acc, collect_emit, &sum);
	SIFT_CHECK(sum == 7 && acc.n == 0 && acc.aux == 1);
	sift_tiered_drain_acc(NULL, &acc, collect_emit, &sum);
	SIFT_CHECK(sum == 7 && acc.n == 0 && acc.aux == 1);
	acc = (AggAcc) {0};
	sift_tiered_add_nan(&acc);
	sift_tiered_drain_acc(NULL, &acc, collect_emit, &sum);
	SIFT_CHECK(sum == 7 && acc.n == 0 && acc.aux == 1);
}

typedef struct FusedExpect
{
	uint64		arm_counts[4][16];
	uint64		total_entries;
} FusedExpect;

static void
fused_visit(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	FusedExpect *ex = arg;

	(void) val;
	ex->total_entries++;
	while (mask != 0)
	{
		const int	arm = __builtin_ctzll(mask);

		ex->arm_counts[gid][arm]++;
		mask &= mask - 1;
	}
}

static void
test_fused_distinct_and_buckets(void)
{
	/* Small radix_cap = 64 to exercise bucket mode and multi-pass dedup with mask ORing */
	SiftFusedDistinct *f = sift_fused_create_ex(CurrentMemoryContext, 16 * 1024 * 1024, 64);
	FusedExpect ex = {0};

	for (uint32 round = 0; round < 3; round++)
	{
		for (uint32 g = 0; g < 4; g++)
		{
			for (uint64 v = 0; v < 200; v++)
			{
				uint64		mask = UINT64CONST(1) << 0;

				if (v % 2 == 0)
					mask |= UINT64CONST(1) << 1;
				if (v % 3 == 0 && round == 1)
					mask |= UINT64CONST(1) << 2;
				if (v == 0 && round == 2)
					mask |= UINT64CONST(1) << 15;
				SIFT_CHECK(sift_fused_add(f, g, v, mask));
			}
		}
	}
	sift_fused_each(f, fused_visit, &ex);
	SIFT_CHECK(ex.total_entries == 4 * 200);
	for (uint32 g = 0; g < 4; g++)
	{
		SIFT_CHECK(ex.arm_counts[g][0] == 200);
		SIFT_CHECK(ex.arm_counts[g][1] == 100);
		SIFT_CHECK(ex.arm_counts[g][2] == 67);
		SIFT_CHECK(ex.arm_counts[g][15] == 1);
	}
	sift_fused_free(f);
}

/* The move of a fused set to buckets counts the array of the buckets and the first room of each it fills */
static void
test_fused_buckets_count_their_first_room(void)
{
	SiftFusedDistinct *f = sift_fused_create_ex(CurrentMemoryContext, 16 * 1024 * 1024, 64);
	uint64		v = 0;

	while ((f->count + 1) * 10 <= f->cap * 7)
		SIFT_CHECK(sift_fused_add(f, 0, v++, 1));
	f->budget = sift_fused_bytes(f) + (f->count + 1) * 2 * sizeof(SiftFusedEntry);
	SIFT_CHECK(!sift_fused_add(f, 0, v, 1));
	SIFT_CHECKF(f->bk == NULL && sift_fused_bytes(f) <= f->budget, "%llu bytes in buckets past a budget of %llu", (unsigned long long) sift_fused_bytes(f),
				(unsigned long long) f->budget);
	sift_fused_free(f);
}

int
main(void)
{
	test_fused_buckets_count_their_first_room();
	test_tiered_inline_and_transitions();
	test_tiered_dense_bitset_and_expand();
	test_tiered_budget_exhaustion_preserves_state();
	test_tiered_drain_twice_keeps_nan();
	test_fused_distinct_and_buckets();
	puts("test_tiered_fused: ok");
	return 0;
}
