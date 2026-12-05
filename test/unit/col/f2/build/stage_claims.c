/*
 * test/unit/col/f2/build/stage_claims.c - col/f2/build/stage.c and stage_merge.c: partitions merge bucket by bucket, the heaviest bucket and in it
 * the heaviest partition first, so the spill files of the scan leave sooner than when the heaviest partitions go first wherever they are; a merge
 * opens every slice at once (no reduce pass) when their cursors fit the budget, past the 512 a pass once took, and its own spill handles stay under
 * PostgreSQL's descriptors.
 */
#include "postgres.h"

#include "storage/fd.h"

#include "col/f2/build/stage_int.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NPARTS	12
#define NBUCK	4

/* A serial stage of NPARTS partitions over NBUCK buckets, one staged slice of weight[p] compressed bytes in each */
static SiftF2Stage *
serial_stage(const uint32 *weight)
{
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	st->nparts = NPARTS;
	st->nbuckets = NBUCK;
	st->part_head = palloc(NPARTS * sizeof(int));
	st->local = palloc0(NPARTS * sizeof(StageLocalSlice));
	for (int p = 0; p < NPARTS; p++)
	{
		st->local[p] = (StageLocalSlice) {.s = {.part_idx = (uint32) p,.comp_len = weight[p],.in_spill = true},.next_in_part = -1};
		st->part_head[p] = p;
	}
	return st;
}

/* The bytes of spill files held, summed over the merges of an order: a bucket's files go once its last partition merged */
static uint64
held_bytes(const uint32 *order, const uint32 *weight)
{
	uint64		bucket[NBUCK] = {0};
	uint32		rem[NBUCK] = {0};
	uint64		live = 0;
	uint64		area = 0;

	for (int p = 0; p < NPARTS; p++)
	{
		bucket[p % NBUCK] += weight[p];
		rem[p % NBUCK]++;
		live += weight[p];
	}
	for (int i = 0; i < NPARTS; i++)
	{
		area += live;
		if (--rem[order[i] % NBUCK] == 0)
			live -= bucket[order[i] % NBUCK];
	}
	return area;
}

static void
test_claim_order(void)
{
	static const uint32 weight[NPARTS] = {1, 10, 2, 30, 5, 4, 3, 7, 8, 6, 9, 11};
	static const uint32 want[NPARTS] = {3, 11, 7, 1, 9, 5, 8, 4, 0, 10, 6, 2};
	SiftF2Stage *st = serial_stage(weight);
	uint32		order[NPARTS];
	uint32		rem[SIFT_STAGE_DIRECT_BUCKETS];
	uint32		heaviest_first[NPARTS];

	sift_f2_stage_claim_order(st, order, rem);
	for (int i = 0; i < NPARTS; i++)
		SIFT_CHECKF(order[i] == want[i], "claim %d is partition %u (want %u)", i, order[i], want[i]);
	for (int b = 0; b < SIFT_STAGE_DIRECT_BUCKETS; b++)
		SIFT_CHECKF(rem[b] == (b < NBUCK ? NPARTS / NBUCK : 0), "bucket %d has %u partitions", b, rem[b]);
	for (int i = 0; i < NPARTS; i++)
		heaviest_first[i] = (uint32) i;
	for (int i = 0; i < NPARTS; i++)
		for (int j = i + 1; j < NPARTS; j++)
			if (weight[heaviest_first[j]] > weight[heaviest_first[i]])
			{
				uint32		t = heaviest_first[i];

				heaviest_first[i] = heaviest_first[j];
				heaviest_first[j] = t;
			}
	SIFT_CHECKF(held_bytes(order, weight) < held_bytes(heaviest_first, weight) * 3 / 4, "bucket order holds %" PRIu64 " byte-merges, heaviest first %" PRIu64,
				held_bytes(order, weight), held_bytes(heaviest_first, weight));
	pgshim_reset();
}

static void
test_merge_fanin(void)
{
	SiftF2Stage st = {.budget = (Size) 64 << 20};
	SiftF2StageSlice *s = palloc0(5000 * sizeof(SiftF2StageSlice));

	for (int i = 0; i < 5000; i++)
		s[i] = (SiftF2StageSlice) {.raw_len = 8192,.in_spill = true};
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 2000, true) == 2000, "2000 slices of 8 kB merge in one pass at 64 MB");
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 2730, "5000 slices merge 2730 at a time at 64 MB");
	st.budget = (Size) 1 << 20;
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 42, "1 MB merges 42 cursors of 24 kB");
	for (int i = 0; i < 5000; i++)
		s[i].raw_len = 1 << 20;
	st.budget = (Size) 512 << 20;
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 1985, "512 MB merges 1985 cursors of a 256 kB chunk");
	st.budget = 128 * 1024;
	for (int i = 0; i < 5000; i++)
		s[i].raw_len = 132000;
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 4368, true) == 16);
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 4368, false) == SIFT_STAGE_FANIN_CAP);
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 9, true) == 9);
	pgshim_reset();
}

static void
test_own_fds(void)
{
	max_safe_fds = 1000;
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 10) == 10);
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 4000) == 500);
	SIFT_CHECK(sift_f2_stage_own_fds(128 * 1024, 4000) == 16);
	max_safe_fds = 20;
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 4000) == 16);
}

int
main(void)
{
	pgshim_keep();
	test_claim_order();
	test_merge_fanin();
	test_own_fds();
	printf("stage claims: bucket by bucket heaviest first, single-pass fan-in, own handles under max_safe_fds\n");
	return sift_check_summary();
}
