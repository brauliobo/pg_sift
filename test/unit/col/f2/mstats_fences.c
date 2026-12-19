/*
 * test/unit/col/f2/mstats_fences.c - the histogram fences of the mergeable statistics of a part (col/f2/mstats.c) stand at the quantiles of the values a part holds, whatever the order the
 * writer hands them in: each fence is a value whose rows cover the rank of its quantile, give or take 1.5% of the rows.
 */
#include "postgres.h"
#undef fprintf
#undef printf

#include "col/f2/mstats.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NVALS	100

/* the rows of value v: 1300 to 1399, as uneven as a column of a real part */
static uint64
rows_of(int v)
{
	return 1300 + (uint64) (v * 37) % 100;
}

/* each fence f of the part (sift_mstats_finish frees the builder) lies on the rows of its quantile: the rows below f are at most the rank, the rows up to f at least the rank, within the tolerance */
static void
check_fences(SiftMStatsBuilder *b, uint64 total)
{
	uint64		len;
	void	   *blob = sift_mstats_finish(b, 1, total, &len);
	SiftMStats	ms;
	int64		f[SIFT_MSTATS_HIST_BINS + 1];
	const double slack = 0.015 * (double) total;

	SIFT_CHECK(sift_mstats_open(blob, len, 1, 1, &ms) == NULL);
	SIFT_CHECK(sift_mstats_col_hist(&ms, 0, f) == SIFT_MSTATS_HIST_BINS);
	SIFT_CHECK(f[0] == 0 && f[SIFT_MSTATS_HIST_BINS] == NVALS - 1);
	for (int i = 1; i < SIFT_MSTATS_HIST_BINS; i++)
	{
		const double rank = (double) i * (double) (total - 1) / SIFT_MSTATS_HIST_BINS;
		uint64		below = 0;

		for (int v = 0; v < f[i]; v++)
			below += rows_of(v);
		SIFT_CHECK((double) below <= rank + slack && (double) (below + rows_of((int) f[i])) >= rank - slack);
	}
	pfree(blob);
}

int
main(void)
{
	SiftMStatsBuilder *sorted = sift_mstats_begin(1),
			   *mixed = sift_mstats_begin(1);
	uint64		total = 0;

	for (int v = 0; v < NVALS; v++)
	{
		sift_mstats_add_int(sorted, 0, v, rows_of(v));
		total += rows_of(v);
	}
	for (uint64 r = 0; r < 1400; r++)
		for (int v = 0; v < NVALS; v++)
			if (r < rows_of((v * 61) % NVALS))
				sift_mstats_add_int(mixed, 0, (v * 61) % NVALS, 1);
	check_fences(sorted, total);
	check_fences(mixed, total);
	return 0;
}
