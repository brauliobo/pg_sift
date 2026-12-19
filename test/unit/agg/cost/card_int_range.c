/*
 * agg/cost/card_int_range.c - a range over an integer leaf counts whole values: with fences at the exact ranks of a uniform leaf (0..99, 100 rows each),
 * the estimate of a range of many values is its exact count within 2%, and of the lowest or the highest value alone within 5% (a fence is a rank inside its value).
 * A skewed leaf (a long tail: value 8 holds 252 of 3988 rows, values past 250 a few each) goes through the writer of a part and the fold of the planner: its common values
 * count exactly and the histogram describes the rows they leave, so a range of heavy values is its count and a range the histogram answers is its count within the rank error of
 * the sketch (1% of the rows): from one part, from two parts the planner folds, and from the part their compaction merges.
 */
#include "postgres.h"
#undef fprintf
#undef printf

#include <math.h>

#include "agg/cost/card_est.h"
#include "col/f2/agg/card_mstats.h"
#include "col/f2/mstats.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NVALS	100
#define PER_VAL 100
#define NROWS	(NVALS * PER_VAL)
#define SKEW_ROWS (4 * 997)

typedef struct Case
{
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	double		tol;			/* of the rows */
	double		slack;			/* rows on top: the rank error of the sketch the fences come from */
} Case;

static const Case cases[] = {
	{false, true, 0, 9, 0.02},
	{true, true, 10, 29, 0.02},
	{true, true, 37, 61, 0.02},
	{true, false, 90, 99, 0.02},
	{false, true, 0, 0, 0.05},
	{true, false, 99, 99, 0.05},
};

static const Case skew_cases[] = {
	{false, true, 0, 8, 0.02},
	{true, true, 9, 10, 0.02},
	{true, true, 10, 20, 0.02},
	{true, true, 24, 40, 0.02, SKEW_ROWS / 100},
	{true, true, 100, 300, 0.05, SKEW_ROWS / 100},
	{true, false, 250, 1000, 0, SKEW_ROWS / 100},
};

static int64
skew_value(int g)
{
	return (int64) rint(1000.0 / (1.0 + (double) (g % 997) / 8.0));
}

static int64
uniform_value(int g)
{
	return g / PER_VAL;
}

/* the rows g < nrows whose value is in the range of the case */
static double
counted(const Case *c, int64 (*value) (int), int nrows)
{
	double		n = 0;

	for (int g = 0; g < nrows; g++)
		n += (!c->has_lo || value(g) >= c->lo) && (!c->has_hi || value(g) <= c->hi);
	return n;
}

static void
check_cases(const SiftCardStatsView *view, const Case *cases, size_t n, int64 (*value) (int))
{
	for (size_t i = 0; i < n; i++)
	{
		const Case *c = &cases[i];
		SiftCardPred p = {.kind = SCP_RANGE, .has_lo = c->has_lo, .has_hi = c->has_hi, .lo = c->lo, .hi = c->hi};
		SiftCardQuery q = {.preds = &p, .npreds = 1, .lead_col = -1};
		const double rows = counted(c, value, (int) view->total_live_rows);
		SiftCardEst est;

		sift_card_estimate(view, &q, &est);
		SIFT_CHECKF(fabs(est.est_rows - rows) <= c->tol * rows + c->slack, "range [%lld, %lld]: %.1f rows, %.0f counted",
					(long long) c->lo, (long long) c->hi, est.est_rows, rows);
	}
}

/* the statistics of the part that holds the rows g of the skewed leaf with g % nparts == part */
static void *
skewed_part(int part, int nparts, uint64 *len)
{
	SiftMStatsBuilder *b = sift_mstats_begin(1);

	for (int g = part; g < SKEW_ROWS; g += nparts)
		sift_mstats_add_int(b, 0, skew_value(g), 1);
	return sift_mstats_finish(b, 1, SKEW_ROWS / nparts, len);
}

/* the statistics of the skewed leaf as the planner folds them from the parts */
static void
fold_skewed(SiftColCardStats *cs, void *const *blobs, const uint64 *lens, int nparts)
{
	F2CardMStatsSrc src[2];

	memset(src, 0, sizeof(src));
	for (int k = 0; k < nparts; k++)
	{
		SIFT_CHECK(sift_mstats_open(blobs[k], lens[k], 1, 0, &src[k].ms) == NULL);
		src[k].has_ms = true;
		src[k].weight = 1.0;
		src[k].part_rows = SKEW_ROWS / nparts;
	}
	memset(cs, 0, sizeof(*cs));
	cs->flags = SIFT_CSTAT_HAS_RANGE;
	cs->total_rows = SKEW_ROWS;
	cs->min_i64 = 8;
	cs->max_i64 = 1000;
	sift_f2_card_fill_col_stats(cs, src, nparts, 0, SKEW_ROWS, SKEW_ROWS, SKEW_ROWS);
}

static void
uniform_leaf(SiftColCardStats *cs)
{
	memset(cs, 0, sizeof(*cs));
	cs->flags = SIFT_CSTAT_HAS_RANGE | SIFT_CSTAT_HAS_NDV | SIFT_CSTAT_HAS_HIST;
	cs->total_rows = NROWS;
	cs->ndv_est = NVALS;
	cs->min_i64 = 0;
	cs->max_i64 = NVALS - 1;
	cs->n_hist = SIFT_CARD_HIST_BUCKETS;
	for (int i = 0; i <= SIFT_CARD_HIST_BUCKETS; i++)
		cs->hist_bounds[i] = (int64) i * (NROWS - 1) / SIFT_CARD_HIST_BUCKETS / PER_VAL;
}

int
main(void)
{
	SiftColCardStats cs,
				skew;
	SiftCardStatsView view = {.total_live_rows = NROWS, .total_granules = 10, .ncols = 1, .cols = &cs},
				skew_view = {.total_live_rows = SKEW_ROWS, .total_granules = 10, .ncols = 1, .cols = &skew};
	void	   *one[1],
			   *two[2];
	uint64		one_len[1],
				two_len[2];

	uniform_leaf(&cs);
	check_cases(&view, cases, lengthof(cases), uniform_value);
	one[0] = skewed_part(0, 1, &one_len[0]);
	fold_skewed(&skew, one, one_len, 1);
	check_cases(&skew_view, skew_cases, lengthof(skew_cases), skew_value);
	two[0] = skewed_part(0, 2, &two_len[0]);
	two[1] = skewed_part(1, 2, &two_len[1]);
	fold_skewed(&skew, two, two_len, 2);
	check_cases(&skew_view, skew_cases, lengthof(skew_cases), skew_value);
	one[0] = sift_mstats_merge((const void *const *) two, two_len, 2, &one_len[0]);
	fold_skewed(&skew, one, one_len, 1);
	check_cases(&skew_view, skew_cases, lengthof(skew_cases), skew_value);
	return sift_check_summary();
}
