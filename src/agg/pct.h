#ifndef SIFT_AGG_PCT_H
#define SIFT_AGG_PCT_H

#include "postgres.h"

#include "nodes/primnodes.h"

extern bool sift_agg_pct_cont_of(const Aggref *a);
extern void sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi);
extern double sift_agg_pct_interpolate(double fraction, int64 n, int64 lo, int64 hi, double first, double second);

#endif
