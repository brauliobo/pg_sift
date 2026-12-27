/*
 * agg/call_raises.h - whether a builtin function raises for some values of its arguments (agg/call_raises.c)
 */
#ifndef SIFT_AGG_CALL_RAISES_H
#define SIFT_AGG_CALL_RAISES_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

extern bool agg_builtin_call_raises_queries(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
extern bool agg_builtin_fid_raises(Oid fid, List *args, Oid result, Oid inputcollid,
								   bool unfolded, int in_body, bool unrun, bool unplanned,
								   Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
/*
 * The volatile builtin of C symbol src neither raises nor has an effect beyond its own value for args: a random number, a clock, a random UUID of no argument. Any other may raise
 * (random of bounds, a file, a large object, a sample) or change what the session sees (a seed, a transaction id)
 */
extern bool agg_volatile_call_quiet(const char *src, List *args);
/* The entry is a scan that raises by itself: a table function, a sampled relation, a materialized view of no data */
extern bool agg_rte_raises_itself(const RangeTblEntry *rte);
/* A value of the type is compared by a comparison of a user's: a range of a user's type, or an array or composite that holds a value of one */
extern bool agg_type_user_compared(Oid type);

#endif
