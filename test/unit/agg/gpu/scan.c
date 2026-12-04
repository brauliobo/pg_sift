/*
 * test/unit/agg/gpu/scan.c - the candidates of a GPU top-N (agg/gpu/scan.c): the batches of a scan each bring their best rows, and the backend keeps twice the k of the LIMIT at most, so a
 * scan of many batches holds as many candidates as one batch does, and the k it keeps are the k best of all of them. COUNT(DISTINCT) beside other aggregates is counted by
 * the dense groups of the main job: groups too many for a dense job of those aggregates are left to the CPU, not counted 0.
 */
#include "postgres.h"

#include "agg/gpu/scan.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define BATCHES		20
#define PER_BATCH	2000
#define K			10

static void
locate(const SiftGpuPlan *p, uint32 i, uint32 *part_id, uint64 *part_gen, uint32 *granule)
{
	*part_id = 0;
	*part_gen = 1;
	*granule = i;
}

static int64
key_of(int b, int i)
{
	return (int64) ((uint64) (b * PER_BATCH + i) * 2654435761u % 1000003);
}

static void
test_candidates_stay_within_twice_k(void)
{
	const SiftGpuOps ops = {.locate = locate};
	SiftGpuPlan plan = {.ops = &ops};
	Exec		x = {.plan = &plan};
	TopnTake	t = {.cap = 1024,.k = K,.desc = true};
	int64	   *cand = palloc(2 * PER_BATCH * sizeof(int64));
	uint32		peak = 0,
				above = 0;

	t.cand = palloc(t.cap * sizeof(SiftGpuCand));
	for (int b = 0; b < BATCHES; b++)
	{
		const SiftVkResult res = {.cand = cand,.ncand = PER_BATCH};

		for (int i = 0; i < PER_BATCH; i++)
		{
			cand[2 * i] = key_of(b, i);
			cand[2 * i + 1] = (int64) b << 32 | i;
		}
		take_cand(&x, &res, &t);
		peak = Max(peak, t.cap);
	}
	SIFT_CHECK(peak == 1024);
	cand_keep(&t);
	sift_nth_sort(t.cand, t.n, sizeof(SiftGpuCand), cand_cmp, &t);
	for (int i = 1; i < K; i++)
		SIFT_CHECK(t.cand[i - 1].key >= t.cand[i].key);
	for (int b = 0; b < BATCHES; b++)
		for (int i = 0; i < PER_BATCH; i++)
			above += key_of(b, i) > t.cand[K - 1].key;
	SIFT_CHECK(t.n == K && above < K);
	pgshim_reset();
}

/* The main job folds a group once per batch it runs: the pairs COUNT(DISTINCT) counted for the group are added at the first fold, none at the others */
static void
test_distinct_counts_fold_once(void)
{
	int64		dcount[2] = {7, ((int64) 1 << SIFT_VK_COUNT_BITS) | 3};
	Exec		x = {.dist = true,.dcount = dcount};
	int64		total = 0;

	for (int batch = 0; batch < 4; batch++)
		total += distinct_take(&x, 0) + distinct_take(&x, 1);
	SIFT_CHECKF(total == 10, "the distinct counts of 4 batches add to %lld, not 10", (long long) total);
}

/* one key of width + 2 dense slots, naggs aggregates beside COUNT(DISTINCT): the kernel of the main job and whether the device counts the distinct values */
static const char *
distinct_finish(uint32 width, uint32 naggs, SiftVkMode *mode)
{
	SiftGpuPlan plan = {.rows = 4000,.zrange = {true, true},.zmin = {0, 0},.zmax = {width, 1000}};
	SiftGpuQuery q = {0};
	SiftGpuEmit em = {.key_slot = {0},.dist_slot = 1,.dist_reg = 1};
	Exec		x = {.q = &q,.em = &em,.plan = &plan,.job = {.nkeys = 1,.naggs = naggs}};
	const char *why;

	choose_kernel(&x);
	why = choose_finish(&x);
	*mode = x.job.mode;
	pgshim_reset();
	return why;
}

static void
test_distinct_beside_aggregates_needs_dense_groups(void)
{
	const uint32 naggs = 1,
				cap = SIFT_VK_MAX_DENSE_WORDS / (1 + 3 * naggs);
	const uint32 widths[] = {cap - 3, cap - 1, cap + 1000, SIFT_VK_MAX_DENSE_WORDS - 3};
	SiftVkMode	mode;

	for (int i = 0; i < lengthof(widths); i++)
	{
		const char *why = distinct_finish(widths[i], naggs, &mode);

		SIFT_CHECKF((why == NULL) == (mode == SIFT_VK_DENSE), "width %u: main job mode %d, the device counts COUNT(DISTINCT): %d", widths[i], (int) mode, why == NULL);
	}
	SIFT_CHECK(distinct_finish(cap - 3, naggs, &mode) == NULL && mode == SIFT_VK_DENSE);
	SIFT_CHECK(distinct_finish(cap + 1000, naggs, &mode) != NULL && mode == SIFT_VK_HASH);
	SIFT_CHECK(distinct_finish(SIFT_VK_MAX_DENSE_WORDS - 3, 0, &mode) == NULL);
}

int
main(void)
{
	test_distinct_counts_fold_once();
	test_distinct_beside_aggregates_needs_dense_groups();
	test_candidates_stay_within_twice_k();
	return sift_check_summary();
}
