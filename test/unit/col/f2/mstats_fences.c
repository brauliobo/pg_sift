/*
 * test/unit/col/f2/mstats_fences.c - the histogram fences of the mergeable statistics of a part (col/f2/mstats.c) stand at the quantiles of the rows its common values leave, whatever
 * the order the writer hands them in: each fence is a value whose rows cover the rank of its quantile, give or take 1.5% of those rows.
 */
#include "postgres.h"
#undef fprintf
#undef printf

#include "col/f2/portable.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NVALS	100

/* the rows of value v: 1300 to 1399, as uneven as a column of a real part */
static uint64
rows_of(int v)
{
	return 1300 + (uint64) (v * 37) % 100;
}

/* the rows of value v the histogram describes: none when the common values list it */
static uint64
rest_rows(const SiftMStatsMcv *mcvs, int n_mcv, int v)
{
	for (int i = 0; i < n_mcv; i++)
		if ((int64) mcvs[i].val_or_hash == v)
			return 0;
	return rows_of(v);
}

/*
 * each fence f of the part (sift_mstats_finish frees the builder) lies on the rows of its quantile among the rows the common values leave: the rows below f are at most the
 * rank, the rows up to f at least the rank, within the tolerance
 */
static void
check_fences(SiftMStatsBuilder *b, uint64 total)
{
	uint64		len,
				rest = 0;
	void	   *blob = sift_mstats_finish(b, 1, total, &len);
	SiftMStats	ms;
	SiftMStatsMcv mcvs[SIFT_MSTATS_MCV_MAX];
	int64		f[SIFT_MSTATS_HIST_BINS + 1];
	int			n_mcv,
				lo = 0,
				hi = NVALS - 1;

	SIFT_CHECK(sift_mstats_open(blob, len, 1, 1, &ms) == NULL);
	SIFT_CHECK(sift_mstats_col_get(&ms, 0).flags & SIFT_MCOL_HIST_REST);
	n_mcv = sift_mstats_col_mcvs(&ms, 0, mcvs, SIFT_MSTATS_MCV_MAX);
	for (int v = 0; v < NVALS; v++)
		rest += rest_rows(mcvs, n_mcv, v);
	while (rest_rows(mcvs, n_mcv, lo) == 0)
		lo++;
	while (rest_rows(mcvs, n_mcv, hi) == 0)
		hi--;
	SIFT_CHECK(sift_mstats_col_hist(&ms, 0, f) == SIFT_MSTATS_HIST_BINS);
	SIFT_CHECK(f[0] == lo && f[SIFT_MSTATS_HIST_BINS] == hi);
	for (int i = 1; i < SIFT_MSTATS_HIST_BINS; i++)
	{
		const double rank = (double) i * (double) (rest - 1) / SIFT_MSTATS_HIST_BINS,
					slack = 0.015 * (double) rest;
		uint64		below = 0;

		for (int v = 0; v < f[i]; v++)
			below += rest_rows(mcvs, n_mcv, v);
		SIFT_CHECK((double) below <= rank + slack && (double) (below + rest_rows(mcvs, n_mcv, (int) f[i])) >= rank - slack);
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
