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

/*
 * The function named name (int4pl, int48mul, int8um, int2abs) is an integer operation that may overflow its type for the arguments args, of the rows the conditions quals (an AND or a list
 * of conjuncts, NULL: none) keep, whose Vars are of the range table rtable (NIL: none): false for any other function
 */
extern bool agg_int_op_overflows(const char *name, List *args, Node *quals, List *rtable);
/* n is an integer constant as written (an int4 one widened to bigint) of a value from lo to hi, or a NULL one when null_ok */
extern bool agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok);
/* true when integer expression n is bounded within [lo, hi] (or NULL) under quals/rtable */
extern bool agg_int_expr_in(Node *n, int64 lo, int64 hi, Node *quals, List *rtable);
/* generate_series of the arguments args raises for some of their values: a step of 0, a NaN or an infinity of numeric or timestamp bounds; only an integer series of a
 * constant step other than 0 cannot */
extern bool agg_series_raises(List *args);
/* q with the conjuncts of n appended: n split through lists and ANDs */
extern List *agg_append_and_quals(List *q, Node *n);
/* true when DATE expression n stays within [lo, hi] (or is NULL, or infinite when allow_inf) under quals */
extern bool agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable);
/* true when TIMESTAMP/TIMESTAMPTZ/DATE expression n stays within [lo_us, hi_us] microseconds since 2000-01-01 (or is NULL, or infinite when allow_inf) under quals */
extern bool agg_time_in_range(Node *n, int64 lo_us, int64 hi_us, bool allow_inf, Node *quals, List *rtable);
/* finite [lo_out, hi_out] bounds for DATE expression n from quals/CTE VALUES */
extern bool agg_date_arg_bounds(const Node *n, Node *quals, List *rtable, List *queries, int32 *lo_out, int32 *hi_out);
/* true when ts_arg (DATE/TIMESTAMP/TIMESTAMPTZ expression) is safely bounded away from 22008 in quals/CTE VALUES */
extern bool agg_ts_arg_safe_in_quals(const Node *ts_arg, Node *quals, List *rtable, List *queries, bool check_hi);
/* conservative [min_days, max_days] shift bounds for a constant or VALUES INTERVAL expression; false if unbounded */
extern bool agg_interval_day_bounds(Node *n, List *rtable, List *queries, int64 *min_days, int64 *max_days);
/* calendar field bounds for extract(field FROM date)::int4 (numeric_int4); false if field not bounded or infinity-raising without finite date proof */
extern bool agg_extract_date_range(List *args, Node *quals, List *rtable, int64 *lo, int64 *hi);
/* true when date operation name(args...) cannot raise for values admitted by quals/CTE VALUES */
extern bool agg_date_op_safe(const char *name, List *args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
/* true when n is NULL or a 10-byte TEXTOID Const matching strict ISO YYYY-MM-DD (valid calendar date 0001..9999) */
extern bool agg_const_iso_date(const Node *n, DateADT *out, bool *is_null);
/* true when CoerceViaIO c casts NULL or strict ISO YYYY-MM-DD Const / CaseExpr branches to DATEOID; computes [lo_out, hi_out] if any non-null branch */
extern bool agg_iso_date_cast_bounds(const CoerceViaIO *c, DateADT *lo_out, DateADT *hi_out, bool *has_date);

#endif
