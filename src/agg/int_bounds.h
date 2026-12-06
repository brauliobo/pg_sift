/*
 * agg/int_bounds.h - whether an integer operation of an expression can overflow, from the ranges its constants give its operands (agg/int_bounds.c)
 */
#ifndef SIFT_AGG_INT_BOUNDS_H
#define SIFT_AGG_INT_BOUNDS_H

#include "postgres.h"

#include "nodes/pg_list.h"

/* The function named name (int4pl, int48mul, int8um, int2abs) is an integer operation that may overflow its type for the arguments args: false for any other function */
extern bool agg_int_op_overflows(const char *name, List *args);

#endif
