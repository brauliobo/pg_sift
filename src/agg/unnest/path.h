/*
 * agg/unnest/path.h - jsonb_path_exists(doc, '$[*] ? (<filter>)') (or '$.key[*] ? (<filter>)' of the array doc -> 'key'), doc @? '..' and doc @> '[{"key": value}]' over a jsonb array of objects
 * the index keeps shredded, as a test of the elements of the scan of an unnest (agg/unnest/exists.h): the filter as quals over the element columns, true for an element exactly when PostgreSQL's jsonpath says it is.
 *
 * A member the element lacks, a member that is a JSON null and a member that holds a value of the leaf are the three kinds the scan reads for each element (SIFT_ELEM_KIND_*, agg/vec.h); a comparison of a
 * JSON null is true under != and under none of the others, of a missing key false under all, so that ! is the complement of the three. A value of another JSON type than the literal's is unknown, which the
 * quals could not complement: the literal has the type of the leaf, or the call is not planned. A row whose document the leaves cannot hold (no array, a member of another JSON type than the leaf's, or a
 * row still in the slab) is decided from the heap by the call itself, strict mode and errors included.
 */
#ifndef SIFT_AGG_UNNEST_PATH_H
#define SIFT_AGG_UNNEST_PATH_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/plan/int.h"
#include "agg/unnest/jsonb.h"

/*
 * e is a call this file plans: jsonb_path_exists(doc, path[, vars[, silent]]), doc @? path, doc @> constant array, constant array <@ doc, doc ? 'key', doc ?| keys or doc ?& keys, and on
 * an index a test of an array column with a constant (sift_agg_array_test_call); on a sift_table (table), which reads the row again for the call to decide, a containment of any pattern
 */
extern bool sift_agg_unnest_path_call(const Node *e, bool table);
/* the kind of stream the elements the call tests are: the objects of a jsonpath or a containment, the strings of a key test or of a containment of strings */
extern SiftAggElemFn sift_agg_unnest_path_fn(const Node *e);
/* the call is a jsonpath whose array is $.key[*] of its document: a document without the key is false, a NULL one NULL (any other call is NULL where its array is) */
extern bool sift_agg_unnest_path_keyed(const Node *e);
/* the array the call tests, doc or doc -> 'key'; NULL when e is no such call */
extern const Expr *sift_agg_unnest_path_array(const Node *e, bool table);
/*
 * The members of the object pattern of doc @> '{..}' (constant <@ doc) that are lists of strings, each as the call (doc -> 'key') @> '[..]', and in rest the containment of the other members (NULL
 * when none is left): the clause is true exactly when all of them are. NIL: the clause is no such containment, or no member is a list of strings
 */
extern List *sift_agg_unnest_path_members(const Node *clause, Expr **rest);
/* the document of the containment doc @> '{..}' (constant <@ doc); NULL: the clause is none */
extern const Expr *sift_agg_unnest_path_doc(const Node *clause);
/*
 * The parts of the test over the element columns of rte (which gains the members they read), each a list of quals some element passes: the test is true of a row whose document the leaves hold
 * exactly when the call is (every object of a containment's pattern is a part, one element passes the whole filter of a jsonpath); false: the leaves do not decide it
 */
extern bool sift_agg_unnest_path_quals(const AggPlan *p, SiftAggElemRte *rte, const Node *e, List **parts);
/* the predicate `element column col <op> constant` (a SiftCmpOp of agg/kern/kern.h) of the type of the column: text, boolean or an integer */
extern Expr *sift_agg_unnest_cmp_pred(int col, Oid type, int op, Datum value);

/*
 * agg/unnest/array_test.c: arr @> constant (constant <@ arr), arr && constant and constant = ANY (arr) of an array of text or integers, a call of the planned ones above (on an index, whose leaves of
 * the elements decide it; a row they cannot hold is decided by the call itself). test_call: e is one; test_array: its array side; test_parts: its parts over the element column (each element of a
 * containment's constant a part, an overlap or ANY one part of an equality to any of its values)
 */
extern bool sift_agg_array_test_call(const Node *e);
extern const Expr *sift_agg_array_test_array(const Node *e);
extern List *sift_agg_array_test_parts(const Node *e);
/*
 * the operators the test e takes for a row: one, and a comparison of each element of the row with each value of the constant, the distinct elements a row has on average as the statistics of
 * PostgreSQL say (STATISTIC_KIND_DECHIST), a default without them
 */
extern double sift_agg_array_test_ops(PlannerInfo *root, const Node *e);

/* float8 jsonpath boundary comparisons whose matching rows must be rechecked from the heap */
typedef struct SiftAggPathBound
{
	int			stream;
	int			slot;
	double		value;
} SiftAggPathBound;

extern List *sift_agg_unnest_path_bounds(const SiftAggExt *x);
extern void sift_agg_unnest_path_recheck_rows(uint64 *held, uint32 nrows, const double *values, const uint64 *valid, const uint32 *offsets, double bound);

#endif							/* SIFT_AGG_UNNEST_PATH_H */
