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
	return sift_check_summary();
}
