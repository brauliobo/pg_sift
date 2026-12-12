/*
 * The flat and grouped distinct sets budget both hash tables during growth. A bucket that cannot grow takes more pairs only if deduplication frees at least a quarter of it.
 */
#include "postgres.h"

#include <signal.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/distinct/u64.c"

#define BIG_BUDGET	((uint64) 4 << 30)

volatile sig_atomic_t InterruptPending = false;

static void
test_flat_growth_budget(void)
{
	SiftDistinctU64 *d = sift_du64_create(CurrentMemoryContext, 3 * DU64_FIRST_CAP * sizeof(uint64) - 1);
	const uint64 value = 1;

	SIFT_CHECK(sift_du64_add(d, &value, 1) == 1);
	SIFT_CHECK(!grow(d) && d->cap == DU64_FIRST_CAP);
	d->budget++;
	SIFT_CHECK(grow(d) && d->cap == 2 * DU64_FIRST_CAP);
	SIFT_CHECK(sift_du64_add(d, &value, 1) == 1 && sift_du64_count(d) == 1);
	sift_du64_free(d);
}

static void
test_grouped_growth_budget(void)
{
	SiftDu64G  *d = sift_du64g_create(CurrentMemoryContext, BIG_BUDGET);

	SIFT_CHECK(sift_du64g_add(d, 0, 1));
	d->budget = sift_du64g_bytes(d) + 2 * DU64_FIRST_CAP * sizeof(DuPair) - 1;
	SIFT_CHECK(!pairs_grow(d) && d->cap == DU64_FIRST_CAP);
	d->budget++;
	SIFT_CHECK(pairs_grow(d) && d->cap == 2 * DU64_FIRST_CAP);
	SIFT_CHECK(sift_du64g_add(d, 0, 1) && d->count == 1);
	sift_du64g_free(d);
}

/* the next value from *v whose pair of group 0 goes to bucket 0 */
static uint64
in_bucket0(uint64 *v)
{
	while (pair_hash(*v, 0) >> (64 - DU64G_BUCKET_BITS) != 0)
		(*v)++;
	return (*v)++;
}

/* a grouped set in buckets whose bucket 0 holds `distinct` values and `dups` repeats of its first one, at a budget that holds no more than it has */
static SiftDu64G *
bucket0_at_budget(int distinct, int dups, uint64 *first)
{
	SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, BIG_BUDGET, DU64_FIRST_CAP);
	uint64		v = 0;

	*first = in_bucket0(&v);
	SIFT_CHECK(sift_du64g_add(d, 0, *first));
	for (int i = 1; i < distinct; i++)
		SIFT_CHECK(sift_du64g_add(d, 0, in_bucket0(&v)));
	SIFT_CHECK(buckets_reduce(d, false));
	for (int i = 0; i < dups; i++)
		SIFT_CHECK(sift_du64g_add(d, 0, *first));
	SIFT_CHECK(d->bk != NULL && d->bk[0].n == DU64G_BUCKET_FIRST && d->bk[0].cap == DU64G_BUCKET_FIRST);
	SIFT_CHECK(d->scratch_cap == 2 * DU64G_BUCKET_FIRST);
	d->budget = sift_du64g_bytes(d);
	return d;
}

/* the caller moves the set to the one that spills at its first false: a set that took the pair after one more deduplication would take each next one the same way */
static void
test_bucket_one_pair_short_of_full_is_full(void)
{
	uint64		first;
	SiftDu64G  *d = bucket0_at_budget(DU64G_BUCKET_FIRST - 1, 1, &first);
	int			taken = 0;

	while (taken < 1000 && sift_du64g_add(d, 0, first))
		taken++;
	SIFT_CHECK(taken == 0);
	SIFT_CHECK(d->bk[0].n == DU64G_BUCKET_FIRST - 1);
	sift_du64g_free(d);
}

static void
test_bucket_a_quarter_of_repeats_takes_more(void)
{
	uint64		first;
	SiftDu64G  *d = bucket0_at_budget(DU64G_BUCKET_FIRST * 3 / 4, DU64G_BUCKET_FIRST / 4, &first);

	SIFT_CHECK(sift_du64g_add(d, 0, first));
	SIFT_CHECK(d->bk[0].n == DU64G_BUCKET_FIRST * 3 / 4 + 1);
	sift_du64g_free(d);
}

static void
test_bucket_growth_overlap(void)
{
	uint64		first;
	SiftDu64G  *d = bucket0_at_budget(DU64G_BUCKET_FIRST, 0, &first);
	const uint64 next = 2 * DU64G_BUCKET_FIRST * sizeof(DuPair);

	d->budget += next - 1;
	pgshim_reset_peak_bytes();
	SIFT_CHECK(!sift_du64g_add(d, 0, first));
	SIFT_CHECK(pgshim_peak_bytes() == 0);
	d->budget++;
	SIFT_CHECK(sift_du64g_add(d, 0, first));
	SIFT_CHECK(pgshim_peak_bytes() == next);

	d->budget = sift_du64g_bytes(d) + 2 * d->scratch_cap * sizeof(uint32) - 1;
	SIFT_CHECK(!buckets_reduce(d, false));
	d->budget++;
	SIFT_CHECK(buckets_reduce(d, false));
	SIFT_CHECK(d->bk[0].n == DU64G_BUCKET_FIRST);
	sift_du64g_free(d);
}

/* The move of a grouped set to buckets counts the array of the buckets and the first room of each it fills: a budget that holds the pairs twice over, and not those, keeps the table */
static void
test_buckets_count_their_first_room(void)
{
	SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, BIG_BUDGET, DU64_FIRST_CAP);
	uint64		v = 0;

	while ((d->count + 1) * 10 <= d->cap * 7)
		SIFT_CHECK(sift_du64g_add(d, 0, v++));
	d->budget = sift_du64g_bytes(d) + (d->count + 1) * 2 * sizeof(DuPair);
	SIFT_CHECK(!sift_du64g_add(d, 0, v));
	SIFT_CHECKF(d->bk == NULL && sift_du64g_bytes(d) <= d->budget, "%llu bytes in buckets past a budget of %llu", (unsigned long long) sift_du64g_bytes(d),
				(unsigned long long) d->budget);
	sift_du64g_free(d);
}

int
main(void)
{
	test_buckets_count_their_first_room();
	test_flat_growth_budget();
	test_grouped_growth_budget();
	test_bucket_one_pair_short_of_full_is_full();
	test_bucket_a_quarter_of_repeats_takes_more();
	test_bucket_growth_overlap();
	puts("test_du64: ok");
	return 0;
}
