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

typedef struct SparsePair
{
	uint32		gid;
	uint64		val;
} SparsePair;

typedef struct SparseGroupCount
{
	uint32		gid;
	uint64		count;
} SparseGroupCount;

typedef struct SparseObserved
{
	SparseGroupCount *groups;
	size_t		ngroups;
	size_t		cap;
	uint64		total;
} SparseObserved;

static int
cmp_sparse_pair(const void *a, const void *b)
{
	const SparsePair *x = a;
	const SparsePair *y = b;

	if (x->gid != y->gid)
		return x->gid < y->gid ? -1 : 1;
	return x->val < y->val ? -1 : x->val > y->val;
}

static int
cmp_sparse_group(const void *a, const void *b)
{
	const SparseGroupCount *x = a;
	const SparseGroupCount *y = b;

	return x->gid < y->gid ? -1 : x->gid > y->gid;
}

static void
collect_group_count(void *arg, uint32 gid, uint64 count)
{
	SparseObserved *obs = arg;

	if (obs->ngroups == obs->cap)
	{
		obs->cap = obs->cap == 0 ? 64 : obs->cap * 2;
		obs->groups = realloc(obs->groups, obs->cap * sizeof(*obs->groups));
		SIFT_CHECK(obs->groups != NULL);
	}
	obs->groups[obs->ngroups++] = (SparseGroupCount) {.gid = gid, .count = count};
	obs->total += count;
}

/*
 * Independently deduplicate the accepted (gid, val) prefix and verify every
 * group's distinct count and the summed total match sift_du64g_groups().
 */
static bool
sparse_counts_match(SiftDu64G *d, const uint32 *gids, const uint64 *vals, size_t n)
{
	SparsePair *pairs = n > 0 ? malloc(n * sizeof(*pairs)) : NULL;
	SparseGroupCount *want = n > 0 ? malloc(n * sizeof(*want)) : NULL;
	SparseObserved got = {0};
	size_t		nwant = 0;
	uint64		want_total = 0;
	bool		ok = true;

	SIFT_CHECK(n == 0 || (pairs != NULL && want != NULL));
	for (size_t i = 0; i < n; i++)
		pairs[i] = (SparsePair) {.gid = gids[i], .val = vals[i]};
	if (n > 1)
		qsort(pairs, n, sizeof(*pairs), cmp_sparse_pair);
	for (size_t i = 0; i < n; i++)
	{
		if (i > 0 && pairs[i].gid == pairs[i - 1].gid && pairs[i].val == pairs[i - 1].val)
			continue;
		want_total++;
		if (nwant > 0 && want[nwant - 1].gid == pairs[i].gid)
			want[nwant - 1].count++;
		else
			want[nwant++] = (SparseGroupCount) {.gid = pairs[i].gid, .count = 1};
	}

	sift_du64g_groups(d, collect_group_count, &got);
	if (got.ngroups > 1)
		qsort(got.groups, got.ngroups, sizeof(*got.groups), cmp_sparse_group);

	if (got.total != want_total || got.ngroups != nwant)
		ok = false;
	for (size_t i = 0; ok && i < nwant; i++)
	{
		if (got.groups[i].gid != want[i].gid || got.groups[i].count != want[i].count)
			ok = false;
	}
	free(got.groups);
	free(want);
	free(pairs);
	return ok;
}

static size_t
build_sparse_workload(uint32 *gids, uint64 *vals, size_t n, size_t dense_prefix, uint32 stride)
{
	for (size_t i = 0; i < n; i++)
	{
		if (i < dense_prefix)
		{
			gids[i] = (uint32) (i % 64);
			vals[i] = i;
		}
		else if (i % 5 == 0)
		{
			/* sparse group IDs well past DU64G_FIRST_GIDS, with repeated IDs and duplicate pairs */
			uint32		slot = (uint32) ((i - dense_prefix) / 15) + 1;

			gids[i] = slot * stride;
			vals[i] = (i % 10 == 0) ? (uint64) (slot * 100) : (uint64) i;
		}
		else
		{
			gids[i] = (uint32) (i % 64);
			vals[i] = (i % 7 == 0) ? (uint64) (i - 7) : (uint64) i;
		}
	}
	return n;
}

/*
 * Transition from dense hash table to radix buckets with partial batches,
 * repeated sparse group IDs, duplicate pairs, budget stops, and a negative
 * control proving a dropped final sparse batch is detected.
 */
static void
test_sparse_grouped_prefixes_and_budget_stops(void)
{
	enum
	{
		TOTAL = 973,			/* non-multiple of DU64G_TILE (256) */
		DENSE_PREFIX = 220,		/* crosses radix_cap=256 transition at 180 */
		STRIDE = 512,
		FINAL_BATCH = 73,
	};
	const uint32 batch_sizes[] = {17, 163, 256, 300, 164, FINAL_BATCH};
	uint32		gids[TOTAL];
	uint64		vals[TOTAL];

	build_sparse_workload(gids, vals, TOTAL, DENSE_PREFIX, STRIDE);

	/* Negative control: dropping the final sparse batch must fail verification. */
	{
		SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, BIG_BUDGET, 256);
		size_t		pos = 0;

		for (size_t b = 0; b + 1 < lengthof(batch_sizes); b++)
		{
			uint32		done = sift_du64g_add_batch(d, gids + pos, vals + pos, batch_sizes[b]);

			SIFT_CHECK(done == batch_sizes[b]);
			pos += done;
		}
		SIFT_CHECK(pos == TOTAL - FINAL_BATCH);
		SIFT_CHECK(d->bk != NULL);
		SIFT_CHECK(!sparse_counts_match(d, gids, vals, TOTAL));
		sift_du64g_free(d);
	}

	/* Full sparse stream with partial batches, dense->bucket transition and repeated sparse IDs. */
	{
		SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, BIG_BUDGET, 256);
		size_t		pos = 0;

		for (size_t b = 0; b < lengthof(batch_sizes); b++)
		{
			uint32		done = sift_du64g_add_batch(d, gids + pos, vals + pos, batch_sizes[b]);

			SIFT_CHECK(done == batch_sizes[b]);
			pos += done;
		}
		SIFT_CHECK(pos == TOTAL);
		SIFT_CHECK(d->bk != NULL);
		SIFT_CHECK(d->max_gid >= 40 * STRIDE);
		SIFT_CHECK(sift_du64g_bytes(d) <= d->budget);
		SIFT_CHECK(sparse_counts_match(d, gids, vals, pos));
		sift_du64g_free(d);
	}

	/* Budget stop mid-batch when sparse group IDs outgrow the counter budget after transition. */
	{
		SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, BIG_BUDGET, 256);
		size_t		pos = 0;
		bool		stopped = false;

		/* Feed through the dense->bucket transition first. */
		pos += sift_du64g_add_batch(d, gids, vals, 260);
		SIFT_CHECK(pos == 260 && d->bk != NULL);

		/* Cap budget so several sparse strides fit, then a later sparse gid stops mid-batch. */
		sift_du64g_set_budget(d, sift_du64g_bytes(d) + (uint64) (6 * STRIDE) * sizeof(uint64));
		while (pos < TOTAL)
		{
			uint32		m = (uint32) Min((size_t) 137, TOTAL - pos);
			uint32		done = sift_du64g_add_batch(d, gids + pos, vals + pos, m);

			pos += done;
			if (done < m)
			{
				stopped = true;
				break;
			}
		}
		SIFT_CHECK(stopped && pos > 260 && pos < TOTAL);
		SIFT_CHECK(sift_du64g_bytes(d) <= d->budget);
		SIFT_CHECK(sparse_counts_match(d, gids, vals, pos));
		/* Dropping the last accepted sparse pair must also fail the prefix check. */
		SIFT_CHECK(!sparse_counts_match(d, gids, vals, pos - 1));
		sift_du64g_free(d);
	}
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
	test_sparse_grouped_prefixes_and_budget_stops();
	puts("test_du64: ok");
	return 0;
}
