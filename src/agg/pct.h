#ifndef SIFT_AGG_PCT_H
#define SIFT_AGG_PCT_H

#include "postgres.h"

#include "nodes/primnodes.h"

extern bool sift_agg_pct_cont_of(const Aggref *a, bool *desc);
extern bool sift_agg_pct_disc_of(const Aggref *a, bool *desc);
extern void sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi);
extern int64 sift_agg_pct_disc_pos(double fraction, int64 n);
extern double sift_agg_pct_interpolate(double fraction, int64 n, int64 lo, int64 hi, double first, double second);

#endif
