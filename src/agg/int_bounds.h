/*
 * agg/int_bounds.h - integer and temporal value bounds from constants and conditions (agg/int_bounds.c, agg/date_bounds.c)
 */
#ifndef SIFT_AGG_INT_BOUNDS_H
#define SIFT_AGG_INT_BOUNDS_H

#include "postgres.h"

#include "nodes/nodes.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "utils/date.h"

/* n is an integer constant as written (an int4 one widened to bigint) of a value from lo to hi, or a NULL one when null_ok */
extern bool agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok);
/* true when DATE expression n stays within [lo, hi] (or is NULL, or infinite when allow_inf) under quals */
extern bool agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable);
/* conservative [min_days, max_days] shift bounds for a constant or VALUES INTERVAL expression; false if unbounded */
extern bool agg_interval_day_bounds(Node *n, List *rtable, List *queries, int64 *min_days, int64 *max_days);

#endif
