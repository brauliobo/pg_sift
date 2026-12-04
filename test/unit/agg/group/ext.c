/*
 * test_group_ext - the moments of stddev and variance (agg/group/ext.h): two states combine without overflow when the product of their counts and the square of
 * the difference of their means is past the range of a double but the sum of squares they give is in it, and an overflow that is real is still one.
 */
#include "postgres.h"

#include "test/common/check.h"

#include "agg/group/ext.h"

static SiftMom
moments(int64 n, double value)
{
	SiftMom		m = {0};

	for (int64 i = 0; i < n; i++)
		sift_mom_add(&m, value, false);
	return m;
}

int
main(void)
{
	const double big = 2e153;
	SiftMom		one = moments(1, 0.0),
				many = moments(1000, big),
				huge = moments(1000, 1e300);
	double		var = 0.0;

	sift_mom_merge(&one, &many);
	SIFT_CHECKF(!(one.flags & SIFT_MOM_OVERFLOW), "1 x 1000 rows, means 2e153 apart: the sum of squares is %g", one.sxx);
	SIFT_CHECKF(sift_mom_final(SMF_VAR_POP, &one, &var), "1001 rows have a variance");
	SIFT_CHECKF(fabs(var / (big * big / 1001.0 * (1000.0 / 1001.0)) - 1.0) < 1e-12, "the variance is %g", var);
	one = moments(1, 0.0);
	sift_mom_merge(&one, &huge);
	SIFT_CHECKF(one.flags & SIFT_MOM_OVERFLOW, "means 1e300 apart overflow a double");
	return sift_check_summary();
}
