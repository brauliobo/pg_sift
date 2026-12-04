#include "postgres.h"

#include "agg/sip_cases.h"
#include "test/common/check.h"

static void
check_semijoin(SiftVecType type, int count)
{
	enum { KEYS = 5000 };
	bool		member[KEYS] = {0};
	SiftSipFilter *filter = sift_sip_create(CurrentMemoryContext, type, count + (count == 65), sift_sip_budget_bytes());
	int			passed = 0, absent = 0, false_positives = 0;

	for (int i = 1; i <= count; i++)
	{
		int			key = i * 13 % KEYS;

		member[key] = true;
		sift_sip_insert_i64(filter, key);
	}
	sift_sip_finalize(filter);
	for (int from = 0; from < KEYS; from += SIFT_VEC_LEN)
	{
		Batch		b;

		batch_init(&b, type, Min(SIFT_VEC_LEN, KEYS - from));
		for (int i = 0; i < b.v.len; i++)
		{
			int			row = from + i + 1;

			b.k64[i] = b.k32[i] = row * 7919 % KEYS;
			b.valid[i / 64] |= (uint64) (row % 17 != 0) << (i % 64);
			b.mask[i / 64] |= UINT64CONST(1) << (i % 64);
		}
		passed += sift_sip_probe_vec(filter, &b.v, b.mask, NULL);
		for (int i = 0; i < b.v.len; i++)
		{
			bool		pass = (b.mask[i / 64] >> (i % 64)) & 1;
			bool		valid = (b.valid[i / 64] >> (i % 64)) & 1;
			bool		match = member[b.k32[i]];

			SIFT_CHECK(!pass || valid);
			SIFT_CHECK(!valid || !match || pass);
			absent += valid && !match;
			false_positives += valid && !match && pass;
		}
		batch_free(&b);
	}
	SIFT_CHECK(passed < KEYS);
	SIFT_CHECK(count <= 64 ? false_positives == 0 : 20 * false_positives < absent);
	sift_sip_free(filter);
}

/* a parallel join filter is built again on a rescan in the blocks of its shared segment, whatever work_mem is then: sized within those bytes, it has as many blocks */
static void
check_segment_size(void)
{
	static const int mems[] = {64, 1024, 65536, 1048576};
	static const uint64 ndvs[] = {1, 1000, 1000000, 100000000};
	const int	saved = work_mem;

	for (size_t a = 0; a < lengthof(mems); a++)
		for (size_t n = 0; n < lengthof(ndvs); n++)
		{
			SiftSipFilter *built;

			work_mem = mems[a];
			built = sift_sip_create(CurrentMemoryContext, SVEC_I64, ndvs[n], sift_sip_budget_bytes());
			for (size_t b = 0; b < lengthof(mems); b++)
			{
				SiftSipFilter *again;

				work_mem = mems[b];
				again = sift_sip_create(CurrentMemoryContext, SVEC_I64, ndvs[n], (uint64) built->n_blocks * SIFT_SBBF_BLOCK_BYTES);
				SIFT_CHECKF(again->n_blocks == built->n_blocks, "work_mem %d then %d, %llu keys: %u blocks, then %u", mems[a], mems[b], (unsigned long long) ndvs[n],
							built->n_blocks, again->n_blocks);
				sift_sip_free(again);
			}
			sift_sip_free(built);
		}
	work_mem = saved;
}

int
main(void)
{
	static const int dims[] = {0, 1, 10, 64, 65, 1000, 4000};

	sift_cpu_init();
	sift_aggkern_init();
	for (uint64 seed = 1; seed <= 8; seed++)
	{
		sift_rng_seed(&rng, seed);
		for (int i = 0; i < 8; i++)
			SIFT_CHECKF(sip_case() == 0, "seed %llu case %d", (unsigned long long) seed, i);
	}
	for (size_t i = 0; i < lengthof(dims); i++)
	{
		check_semijoin(SVEC_I32, dims[i]);
		check_semijoin(SVEC_I64, dims[i]);
	}
	check_segment_size();
	return sift_check_summary();
}
