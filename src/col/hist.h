/*
 * col/hist.h - the reader of an integer histogram of equal-depth buckets (nb + 1 fences), shared by the statistics a part merges and the estimates the planner makes.
 */
#ifndef SIFT_COL_HIST_H
#define SIFT_COL_HIST_H

#include "core/host.h"

/*
 * The share of the rows of an integer histogram (nb equal-depth buckets, nb + 1 fences) below the position t: a value v spans [v, v + 1), so the first fence starts at its value,
 * the last ends after its value, and an inner fence, a rank inside the rows of its value, sits at its middle
 */
static inline double
sift_hist_below(const int64 *f, int nb, double t)
{
	double		a = (double) f[0];

	if (t <= a)
		return 0.0;
	for (int b = 0; b < nb; b++)
	{
		const double c = (double) f[b + 1] + (b + 1 < nb ? 0.5 : 1.0);

		if (t < c)
			return (b + (t - a) / (c - a)) / nb;
		a = c;
	}
	return 1.0;
}

/* the share of the rows whose value is in [lo, hi] */
static inline double
sift_hist_range(const int64 *f, int nb, int64 lo, int64 hi)
{
	return Max(0.0, sift_hist_below(f, nb, (double) hi + 1.0) - sift_hist_below(f, nb, (double) lo));
}

#endif							/* SIFT_COL_HIST_H */
