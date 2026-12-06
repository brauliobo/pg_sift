/*
 * agg/int_bounds.h - whether an integer operation of an expression can overflow, from the ranges its constants give its operands (agg/int_bounds.c)
 */
#ifndef SIFT_AGG_INT_BOUNDS_H
#define SIFT_AGG_INT_BOUNDS_H

#include "postgres.h"

#include "nodes/nodes.h"
#include "nodes/pg_list.h"

/*
 * The function named name (int4pl, int48mul, int8um, int2abs) is an integer operation that may overflow its type for the arguments args, of the rows the conditions quals (an AND or a list
 * of conjuncts, NULL: none) keep, whose Vars are of the range table rtable (NIL: none): false for any other function
 */
extern bool agg_int_op_overflows(const char *name, List *args, Node *quals, List *rtable);
/* n is an integer constant as written (an int4 one widened to bigint) of a value from lo to hi, or a NULL one when null_ok */
extern bool agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok);
/* generate_series of the arguments args raises for some of their values: a step of 0, a NaN or an infinity of numeric or timestamp bounds; only an integer series of a
 * constant step other than 0 cannot */
extern bool agg_series_raises(List *args);

#endif
