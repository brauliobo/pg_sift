/*
 * test/unit/col/f2/part/idx.c - SiftPartGenIndex (col/f2/part/idx.h): linear scan up to SIFT_PART_IDX_MIN_PARTS and hash lookup above it, for unsorted part generations.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/part/idx.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
test_base_unchanged_unsorted_part_gens(void)
{
	static const uint64 gens_small[] = {1, 5, 8, 7, 16};
	SiftPartDesc small_parts[5] = {0};
	SiftPartDesc big_parts[24] = {0};
	SiftPartGenIndex ix_small;
	SiftPartGenIndex ix_big;

	for (int i = 0; i < 5; i++)
	{
		small_parts[i].part_gen = gens_small[i];
		small_parts[i].dv_gen = 100 + i;
		small_parts[i].dv_blk = 200 + i;
	}
	sift_part_gen_idx_init(&ix_small, small_parts, 5);
	for (int i = 0; i < 5; i++)
	{
		const SiftPartDesc *found = sift_part_gen_idx_find(&ix_small, gens_small[i]);

		SIFT_CHECKF(found != NULL && found->part_gen == gens_small[i] && found->dv_blk == (BlockNumber) (200 + i),
					"unsorted small SiftPartGenIndex must find part_gen %llu", (unsigned long long) gens_small[i]);
	}
	SIFT_CHECK(sift_part_gen_idx_find(&ix_small, 999) == NULL);
	sift_part_gen_idx_free(&ix_small);

	/* Above SIFT_PART_IDX_MIN_PARTS (16) so SiftPartGenIndex uses hash lookup */
	for (int i = 0; i < 24; i++)
	{
		uint64		g = (uint64) ((i * 7 + 3) % 24) + 1;

		big_parts[i].part_gen = g;
		big_parts[i].dv_gen = 1000 + g;
		big_parts[i].dv_blk = 2000 + (BlockNumber) g;
	}
	sift_part_gen_idx_init(&ix_big, big_parts, 24);
	for (int i = 0; i < 24; i++)
	{
		const SiftPartDesc *found = sift_part_gen_idx_find(&ix_big, big_parts[i].part_gen);

		SIFT_CHECKF(found != NULL && found->part_gen == big_parts[i].part_gen && found->dv_gen == big_parts[i].dv_gen,
					"unsorted >16 SiftPartGenIndex must find part_gen %llu", (unsigned long long) big_parts[i].part_gen);
	}
	SIFT_CHECK(sift_part_gen_idx_find(&ix_big, 25) == NULL);
	sift_part_gen_idx_free(&ix_big);
}

int
main(void)
{
	pgshim_reset();
	test_base_unchanged_unsorted_part_gens();
	return sift_check_summary();
}
