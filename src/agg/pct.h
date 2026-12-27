#ifndef SIFT_AGG_PCT_H
#define SIFT_AGG_PCT_H

#include "postgres.h"

#include "nodes/primnodes.h"

extern void sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi);

#endif
