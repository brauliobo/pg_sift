/*
 * agg/osa/tdigest.c - unit tests for vectorized mergeable T-Digest sketch.
 */
#include <math.h>
#include <stdlib.h>

#include "agg/osa/tdigest.h"
#include "test/common/check.h"

static void
test_uniform_batch(void)
{
	SiftTDigest td;
	double		vals[2048];
	uint64		valid[2048 / 64];
	const int	total = 100000;
	int			produced = 0;

	sift_tdigest_init(&td, CurrentMemoryContext, 200.0);
	while (produced < total)
	{
		uint16		n = 0;

		memset(valid, 0, sizeof(valid));
		for (uint16 i = 0; i < 2048 && produced < total; i++)
		{
			/* Include deterministic NULLs every 5th slot to test validity bitmap handling */
			if ((i % 5) == 0)
			{
				vals[i] = NAN;
			}
			else
			{
				/* Scrambled permutation of [0, total) */
				uint64		x = ((uint64) produced * UINT64CONST(6364136223846793005) + 1) % (uint64) total;

				vals[i] = (double) x;
				valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				produced++;
			}
			n = i + 1;
		}
		sift_tdigest_add_batch_f64(&td, vals, valid, n);
	}
	SIFT_CHECK(sift_tdigest_count(&td) == (uint64) total);
	SIFT_CHECK(sift_tdigest_quantile(&td, 0.0) >= 0.0 && sift_tdigest_quantile(&td, 0.0) <= 10.0);
	SIFT_CHECK(sift_tdigest_quantile(&td, 1.0) >= (double) total - 10.0);
	{
		const double qs[] = {0.01, 0.05, 0.25, 0.50, 0.75, 0.95, 0.99, 0.999};

		for (int i = 0; i < (int) (sizeof(qs) / sizeof(qs[0])); i++)
		{
			const double got = sift_tdigest_quantile(&td, qs[i]);
			const double want = qs[i] * (double) total;
			const double err = fabs(got - want) / (double) total;

			SIFT_CHECK(err < 0.005);
		}
	}
	sift_tdigest_free(&td);
}

static void
test_merge_and_wire(void)
{
	SiftTDigest parts[4];
	SiftTDigest merged;
	const int	per_part = 25000;

	for (int p = 0; p < 4; p++)
		sift_tdigest_init(&parts[p], CurrentMemoryContext, 200.0);
	for (int i = 0; i < per_part * 4; i++)
	{
		/* Bimodal + skewed mixture */
		const double x = (i & 1) ? (double) (i % 1000) : 10000.0 + (double) (i % 5000);

		sift_tdigest_add(&parts[i & 3], x);
	}
	sift_tdigest_init(&merged, CurrentMemoryContext, 200.0);
	for (int p = 0; p < 4; p++)
	{
		const size_t sz = sift_tdigest_encoded_size(&parts[p]);
		uint8	   *buf = palloc(sz);
		SiftTDigest decoded;

		SIFT_CHECK(sift_tdigest_encode(&parts[p], buf, sz) == sz);
		sift_tdigest_init(&decoded, CurrentMemoryContext, 200.0);
		SIFT_CHECK(sift_tdigest_decode(&decoded, buf, sz));
		sift_tdigest_merge(&merged, &decoded);
		sift_tdigest_free(&decoded);
		sift_tdigest_free(&parts[p]);
		pfree(buf);
	}
	SIFT_CHECK(sift_tdigest_count(&merged) == (uint64) (per_part * 4));
	/* Lower half is [0..999], upper half is [10000..14999]: p25 ~ 500, p75 ~ 12500 */
	SIFT_CHECK(fabs(sift_tdigest_quantile(&merged, 0.25) - 500.0) < 30.0);
	SIFT_CHECK(fabs(sift_tdigest_quantile(&merged, 0.75) - 12500.0) < 100.0);
	SIFT_CHECK(fabs(sift_tdigest_disc(&merged, 0.25) - 500.0) < 30.0);
	sift_tdigest_free(&merged);
}

static void
test_special_values(void)
{
	SiftTDigest td;

	sift_tdigest_init(&td, CurrentMemoryContext, 100.0);
	for (int i = 0; i < 10; i++)
		sift_tdigest_add(&td, -INFINITY);
	for (int i = 0; i < 80; i++)
		sift_tdigest_add(&td, (double) i);
	for (int i = 0; i < 5; i++)
		sift_tdigest_add(&td, INFINITY);
	for (int i = 0; i < 5; i++)
		sift_tdigest_add(&td, NAN);
	SIFT_CHECK(sift_tdigest_count(&td) == 100);
	SIFT_CHECK(isinf(sift_tdigest_quantile(&td, 0.0)) && sift_tdigest_quantile(&td, 0.0) < 0);
	SIFT_CHECK(isinf(sift_tdigest_quantile(&td, 0.05)) && sift_tdigest_quantile(&td, 0.05) < 0);
	SIFT_CHECK(fabs(sift_tdigest_quantile(&td, 0.50) - 40.0) < 2.0);
	SIFT_CHECK(isinf(sift_tdigest_quantile(&td, 0.92)) && sift_tdigest_quantile(&td, 0.92) > 0);
	SIFT_CHECK(isnan(sift_tdigest_quantile(&td, 0.98)));
	SIFT_CHECK(isnan(sift_tdigest_quantile(&td, 1.0)));
	sift_tdigest_free(&td);
}

int
main(void)
{
	test_uniform_batch();
	test_merge_and_wire();
	test_special_values();
	return sift_check_summary();
}
