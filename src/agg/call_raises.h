/*
 * agg/call_raises.h - whether a builtin function raises for some values of its arguments (agg/call_raises.c)
 */
#ifndef SIFT_AGG_CALL_RAISES_H
#define SIFT_AGG_CALL_RAISES_H

#include "postgres.h"

#include "nodes/pg_list.h"

/*
 * The builtin function of pg_proc name and C symbol src raises for some values of args: a quals of the conditions of the rows (over the columns of rtable) bound an integer overflow;
 * a range or multirange of a user's type as an argument or the result raises through its subtype's comparison
 */
extern bool agg_builtin_call_raises(const char *name, const char *src, List *args, Oid result, Node *quals, List *rtable);

#endif
