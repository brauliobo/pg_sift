/*
 * agg/cost/card_int_range.c - a range over an integer leaf counts whole values: with fences at the exact ranks of a uniform leaf (0..99, 100 rows each),
 * the estimate of a range of many values is its exact count within 2%, and of the lowest or the highest value alone within 5% (a fence is a rank inside its value).
 */
#include "postgres.h"

#include <math.h>

#include "agg/cost/card_est.h"
#include "test/common/check.h"

#define NVALS	100
#define PER_VAL 100
#define NROWS	(NVALS * PER_VAL)

typedef struct Case
{
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	double		rows;
	double		tol;
} Case;

static const Case cases[] = {
	{false, true, 0, 9, 1000, 0.02},
	{true, true, 10, 29, 2000, 0.02},
	{true, true, 37, 61, 2500, 0.02},
	{true, false, 90, 99, 1000, 0.02},
	{false, true, 0, 0, 100, 0.05},
	{true, false, 99, 99, 100, 0.05},
};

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
	SiftColCardStats cs;
	SiftCardStatsView view = {.total_live_rows = NROWS, .total_granules = 10, .ncols = 1, .cols = &cs};

	uniform_leaf(&cs);
	for (size_t i = 0; i < lengthof(cases); i++)
	{
		const Case *c = &cases[i];
		SiftCardPred p = {.kind = SCP_RANGE, .has_lo = c->has_lo, .has_hi = c->has_hi, .lo = c->lo, .hi = c->hi};
		SiftCardQuery q = {.preds = &p, .npreds = 1, .lead_col = -1};
		SiftCardEst est;

		sift_card_estimate(&view, &q, &est);
		SIFT_CHECKF(fabs(est.est_rows - c->rows) <= c->tol * c->rows, "range [%lld, %lld]: %.1f rows, %.0f counted",
					(long long) c->lo, (long long) c->hi, est.est_rows, c->rows);
	}
	return sift_check_summary();
}
