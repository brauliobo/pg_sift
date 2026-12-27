/*
 * test_cmp - the bisections of core/cmp.h: sift_i64_lower_bound and sift_u64_lower_bound give the first index whose value is not below the key, as a
 * linear scan does, over sorted arrays with runs of equal values, the extremes of the type and keys between, below and above every value.
 */
#include "postgres.h"

#include "core/cachebudget.h"
#include "test/common/testrng.h"
#include "test/common/check.h"

static inline uint32_t
sift_i64_lower_bound(const int64_t *v, uint32_t n, int64_t x)
{
	uint32_t	lo = 0,
				hi = n;

	SIFT_BISECT(uint32_t, m, lo, hi, v[m] < x);
	return lo;
}

static inline uint32_t
sift_u64_lower_bound(const uint64_t *v, uint32_t n, uint64_t x)
{
	uint32_t	lo = 0,
				hi = n;

	SIFT_BISECT(uint32_t, m, lo, hi, v[m] < x);
	return lo;
}

#define MAXN 64

static uint32
scan_i64(const int64 *v, uint32 n, int64 x)
{
	uint32		i = 0;

	while (i < n && v[i] < x)
		i++;
	return i;
}

static uint32
scan_u64(const uint64 *v, uint32 n, uint64 x)
{
	uint32		i = 0;

	while (i < n && v[i] < x)
		i++;
	return i;
}

static void
test_lower_bound_matches_a_scan(void)
{
	SiftRng		r;
	int64		v[MAXN];
	uint64		u[MAXN];

	sift_rng_seed(&r, 42);
	for (int round = 0; round < 20000; round++)
	{
		uint32		n = sift_rng_below(&r, MAXN + 1);
		uint32		spread = 1 + sift_rng_below(&r, 8);

		for (uint32 i = 0; i < n; i++)
		{
			v[i] = round % 3 == 0 ? (int64) sift_rng_next(&r) : (int64) sift_rng_below(&r, spread * MAXN) - MAXN;
			u[i] = round % 3 == 0 ? sift_rng_next(&r) : sift_rng_below(&r, spread * MAXN);
		}
		qsort(v, n, sizeof(int64), sift_cmp_i64);
		qsort(u, n, sizeof(uint64), sift_cmp_u64);
		for (int k = 0; k < 8; k++)
		{
			int64		x = k == 0 ? PG_INT64_MIN : k == 1 ? PG_INT64_MAX : n > 0 && k < 4 ? v[sift_rng_below(&r, n)] :
				(int64) sift_rng_below(&r, spread * MAXN + 2) - MAXN - 1;
			uint64		y = k == 0 ? 0 : k == 1 ? PG_UINT64_MAX : n > 0 && k < 4 ? u[sift_rng_below(&r, n)] :
				sift_rng_below(&r, spread * MAXN + 2);

			SIFT_CHECK(sift_i64_lower_bound(v, n, x) == scan_i64(v, n, x));
			SIFT_CHECK(sift_u64_lower_bound(u, n, y) == scan_u64(u, n, y));
		}
	}
}

int
main(void)
{
	test_lower_bound_matches_a_scan();
	puts("test_cmp: ok");
	return 0;
}
