#include "test/common/tidbridge_cases.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

int
main(void)
{
	for (int seed = 1; seed <= 3; seed++)
	{
		int64_t counts[2 * T_N];

		sift_tidbridge_selftest(seed, 4, counts);
		for (int i = 0; i < T_N; i++)
			SIFT_CHECKF(counts[2 * i] > 0 && counts[2 * i + 1] == 0, "seed %d, check %d", seed, i);
		pgshim_reset();
	}
	return sift_check_summary();
}
