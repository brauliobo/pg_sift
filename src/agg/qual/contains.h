/*
 * agg/qual/contains.h - jsonb containment and equality of a document of an index as tests of the leaves of its paths, which the scan runs as batch quals (agg/qual/contains.c).
 */
#ifndef SIFT_AGG_QUAL_CONTAINS_H
#define SIFT_AGG_QUAL_CONTAINS_H

#include "postgres.h"

#include "agg/engine.h"

/*
 * The conjuncts that a WHERE clause doc @> '{..}' (constant <@ doc), NOT (doc @> '{..}') or doc -> 'k' .. = 'scalar' (doc['k'] = ..) is the conjunction of: tests of the virtual attributes of the
 * leaves of the paths it names (Vars of rel->relid) and doc IS NOT NULL; IS TRUE, IS FALSE and IS NOT TRUE of the containment too. NIL: the clause is none of those, or a leaf does not decide one of
 * its members exactly.
 */
extern List *sift_agg_contains_quals(const SiftAggRel *rel, const Expr *clause);

/*
 * IS [NOT] NULL of a column of the relation with a NOT NULL constraint is a constant, IS [NOT] TRUE or FALSE or NOT of a test of one value that is never NULL (IS [NOT] NULL, not of
 * a row) is the test or its negation, and IS [NOT] UNKNOWN of it a constant: PostgreSQL folds the first in a WHERE but not in a FILTER or a CASE, and the others nowhere (19 makes IS FALSE
 * of it a NOT). NULL: none of them
 */
extern Node *sift_agg_null_test_folded(const SiftAggRel *rel, const Node *n);

#endif							/* SIFT_AGG_QUAL_CONTAINS_H */
