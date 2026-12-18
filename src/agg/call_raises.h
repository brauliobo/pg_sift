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
/* -1 if fid is not a handled extension function, 0 if safe, 1 if it may raise */
extern int	agg_ext_call_raises(Oid fid, List *args, Oid result, Oid inputcollid, bool fixed_args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
extern Node *agg_inner_quals(Node *n);
/*
 * The node raises by itself for some input: a domain's check, a JSON query or constructor, an XML expression, a table function, a sequence's next value, a cast through text
 * (agg_cast_raises), an array of arrays whose dimensions differ, an assignment to a subscript or a subscript of a user's type, IS JSON of a bytea (which checks its encoding)
 */
extern bool agg_node_raises_itself(Node *n);
/*
 * The volatile builtin of C symbol src neither raises nor has an effect beyond its own value for args: a random number, a clock, a random UUID of no argument. Any other may raise
 * (random of bounds, a file, a large object, a sample) or change what the session sees (a seed, a transaction id)
 */
extern bool agg_volatile_call_quiet(const char *src, List *args);
/* The btree family opf compares lt and rt by a function of a user's: its equality operator, the hash functions a hash join by it calls, or its comparison, which a merge join calls */
extern bool agg_btree_pair_user_proc(Oid opf, Oid lt, Oid rt);
/* The entry is a scan that raises by itself: a table function, a sampled relation, a materialized view of no data */
extern bool agg_rte_raises_itself(const RangeTblEntry *rte);
/* An unfolded call in a dropped pre-planning tree whose arguments hold no column or parameter, other than a widening cast of a constant */
extern bool agg_unplanned_const_call(Oid fid, List *args);
/* The sub-select of an ARRAY accumulates arrays (of the type of its column), which raises on arrays of other dimensions */
extern bool agg_sublink_accumulates_arrays(SubLinkType kind, Oid coltype);
/* A support function PostgreSQL calls by fmgr on args (agg/safety.c): one not found raises */
typedef bool (*AggSupportRaises) (Oid fid, List *args, Oid type, Oid inputcollid, void *cx);
/*
 * The hashed test of a sub-select (testexpr) may raise: PostgreSQL hashes each outer value by the hash function of its side, the rows of the sub-select by theirs, and compares those
 * of a hash by the equality of that side, all called by fmgr; an operator of no hash function is not hashed
 */
extern bool agg_hashed_test_raises(Node *testexpr, AggSupportRaises raises, void *cx);
/* The same for the hashed sub-plan sp of the query root plans, whose hash table is built before the first row is tested */
extern bool agg_hashed_test_may_raise(PlannerInfo *root, SubPlan *sp);
/* An operator of a user's may raise by the functions a hash or merge join by it calls: its hash functions and the comparisons of its btree families, though its own function is quiet */
extern bool agg_op_support_raises(const OpExpr *op, AggSupportRaises raises, void *cx);
/*
 * PostgreSQL may derive an equality the query does not name from two of its equalities whose btree family holds a function of a user's, or whose values a comparison of a user's
 * compares: that equality may raise
 */
extern bool agg_query_derives_raising(const Query *q);
/* A value of the type is compared by a comparison of a user's: a range of a user's type, or an array or composite that holds a value of one */
extern bool agg_type_user_compared(Oid type);
extern bool agg_type_user_range(Oid type);
extern bool agg_call_is_raising_name(const char *name);
/* Whether datum_to_json[b]_internal on a value of type t raises for no value (domains, composites and arrays are not in the allowlist) */
extern bool agg_json_value_type_safe(Oid t, bool is_jsonb);

#endif
