#include "postgres.h"

#include "agg/pct.h"
#include "test/common/check.h"

int
main(void)
{
	static const struct
	{
		double fraction;
		int64 n;
		int64 lo;
		int64 hi;
	} cases[] = {
		{0, 4, 0, 0},
		{0.5, 4, 1, 2},
		{0.5, 5, 2, 2},
		{1, 4, 3, 3},
		{0.5, 1, 0, 0},
		{0.5, INT64CONST(1) << 40, (INT64CONST(1) << 39) - 1, INT64CONST(1) << 39},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		int64 lo, hi;

		sift_agg_pct_positions(cases[i].fraction, cases[i].n, &lo, &hi);
		SIFT_CHECK(lo == cases[i].lo && hi == cases[i].hi);
	}
	return sift_check_summary();
}
