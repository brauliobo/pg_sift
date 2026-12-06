/*
 * agg/call_raises.h - whether a builtin function raises for some values of its arguments (agg/call_raises.c)
 */
#ifndef SIFT_AGG_CALL_RAISES_H
#define SIFT_AGG_CALL_RAISES_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

/*
 * The builtin function of pg_proc name and C symbol src raises for some values of args: a quals of the conditions of the rows (over the columns of rtable) bound an integer overflow;
 * a range or multirange of a user's type as an argument or the result raises through its subtype's comparison
 */
extern bool agg_builtin_call_raises(const char *name, const char *src, List *args, Oid result, Node *quals, List *rtable);
/*
 * The node raises by itself for some input: a domain's check, a JSON query or constructor, an XML expression, a table function, a sequence's next value, a cast through text
 * (agg_cast_raises), an array of arrays whose dimensions differ, an assignment to a subscript or a subscript of a user's type
 */
extern bool agg_node_raises_itself(Node *n);
/*
 * The hash table of a hashed sub-plan of the query root plans may raise as it is built, before the first row is tested: PostgreSQL hashes the rows of the sub-select by the hash
 * function of their side and compares those of a hash by the equality of that side, both called by fmgr
 */
extern bool agg_hashed_test_may_raise(PlannerInfo *root, SubPlan *sp);
/* A value of the type is compared by a comparison of a user's: a range of a user's type, or an array or composite that holds a value of one */
extern bool agg_type_user_compared(Oid type);

#endif
