#include "postgres.h"

#include "core/cachebudget.h"
#include "test/common/testrng.h"

#include "test/common/check.h"

typedef struct RadixEnt
{
	int64_t		k1;
	int64_t		k2;
	uint32_t	tie;
} RadixEnt;

#define RADIX_LESS(x, y) ((x)->k1 != (y)->k1 ? (x)->k1 < (y)->k1 : (x)->k2 != (y)->k2 ? (x)->k2 < (y)->k2 : (x)->tie < (y)->tie)
SIFT_DEFINE_SORT(radix_cmp, RadixEnt, RADIX_LESS)

#define RADIX_K1(x) ((x)->k1)
#define RADIX_K2(x) ((x)->k2)
#define RADIX_NOKEY(x) ((int64_t) 0)
#define RADIX_TIE(x) ((x)->tie)

static void *
radix_alloc(size_t bytes)
{
	return palloc_extended(bytes, MCXT_ALLOC_NO_OOM);
}

SIFT_DEFINE_RADIX_SORT(radix_two, RadixEnt, RADIX_K1, RADIX_K2, RADIX_TIE, radix_alloc, pfree, radix_cmp)
SIFT_DEFINE_RADIX_SORT(radix_one, RadixEnt, RADIX_K1, RADIX_NOKEY, RADIX_TIE, radix_alloc, pfree, radix_cmp)

static void
check_sort(int n, int bits1, int bits2, int64_t off1, int64_t off2, uint64_t rs)
{
	uint64_t m1, m2;
	RadixEnt *a, *b;

	m1 = bits1 >= 64 ? UINT64_MAX : ((uint64_t) 1 << bits1) - 1;
	m2 = bits2 >= 64 ? UINT64_MAX : bits2 < 0 ? 0 : ((uint64_t) 1 << bits2) - 1;
	a = palloc(Max(n, 1) * sizeof(RadixEnt));
	b = palloc(Max(n, 1) * sizeof(RadixEnt));
	for (int32 i = 0; i < n; i++)
	{
		a[i].k1 = (int64_t) ((sift_splitmix_next(&rs) & m1) + off1);
		a[i].k2 = (int64_t) ((sift_splitmix_next(&rs) & m2) + off2);
		a[i].tie = (uint32_t) i;
	}
	memcpy(b, a, n * sizeof(RadixEnt));
	radix_cmp(a, n);
	if (bits2 < 0)
		radix_one(b, n);
	else
		radix_two(b, n);
	for (int32 i = 0; i < n; i++)
		SIFT_CHECK(a[i].k1 == b[i].k1 && a[i].k2 == b[i].k2 && a[i].tie == b[i].tie);
	pfree(a);
	pfree(b);
}

int
main(void)
{
	static const int one_sizes[] = {100, 511, 512, 513, 4095, 4096, 32767, 32768, 100000};
	static const int two_sizes[] = {600, 5000, 40000, 70000};
	static const int one_bits[]  = {0, 1, 8, 11, 12, 13, 24, 40, 63, 64};
	static const int first[]     = {0, 3, 12, 24, 64};
	static const int second[]    = {0, 5, 12, 24, 40, 64};
	static const int64_t offsets[] = {0, -524288, INT64_MIN};

	for (uint64_t seed = 1; seed <= 2; seed++)
		for (size_t o = 0; o < lengthof(offsets); o++)
		{
			for (size_t i = 0; i < lengthof(one_bits); i++)
				check_sort(one_sizes[0], one_bits[i], -1, offsets[o], 0, seed);
			for (size_t i = 0; i < lengthof(first); i++)
				for (size_t j = 0; j < lengthof(second); j++)
					check_sort(two_sizes[0], first[i], second[j], offsets[o], offsets[o] / 2, seed);
		}
	for (size_t i = 1; i < lengthof(one_sizes); i++)
		check_sort(one_sizes[i], 64, -1, INT64_MIN, 0, 1);
	for (size_t i = 1; i < lengthof(two_sizes); i++)
		check_sort(two_sizes[i], 64, 64, INT64_MIN, INT64_MIN / 2, 2);
	return 0;
}
