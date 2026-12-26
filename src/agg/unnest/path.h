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
 * The members of the object pattern of doc @> '{..}' (constant <@ doc) that are lists of strings, each as the call (doc -> 'key') @> '[..]', and in rest the containment of the other members (NULL
 * when none is left): the clause is true exactly when all of them are. NIL: the clause is no such containment, or no member is a list of strings
 */
extern List *sift_agg_unnest_path_members(const Node *clause, Expr **rest);
/* the document of the containment doc @> '{..}' (constant <@ doc); NULL: the clause is none */
extern const Expr *sift_agg_unnest_path_doc(const Node *clause);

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
