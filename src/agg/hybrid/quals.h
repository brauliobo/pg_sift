/*
 * agg/hybrid/quals.h - the structured quals of Sift Hybrid Scan: which a sift_col index of format major 2 decides exactly (the planner's side), and how the ones that no index qual makes
 * (lower(col) LIKE 'p%', lower(col) = 'x', col ILIKE 'p%', array && and @>, cardinality(array) op k) become predicates of the scan once their right hand sides are known (the executor's).
 *
 * A qual is pushed with a Const or a Param (a prepared statement's, a LATERAL's, an uncorrelated sub-select's) or any other stable expression without a Var on its right hand side. The
 * right hand side is evaluated when the scan starts and again when a parameter changes (hybrid_rescan). What the store cannot decide for the value it got (a pattern with an upper case
 * letter or a byte above 0x7F, an @> with a NULL element) is left to the heap: the scan then does not claim its quals are exact, and a hit is checked against them.
 */
#ifndef SIFT_HYBRID_QUALS_H
#define SIFT_HYBRID_QUALS_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"

#include "col/col.h"
#include "col/like/simd.h"

typedef enum SiftHybQualKind
{
	SHQ_STD,					/* an index qual: a comparison, = ANY, IS [NOT] NULL on a column; the access method makes its predicate */
	SHQ_IPREFIX,				/* lower(col) LIKE rhs, col ILIKE rhs: a prefix, or the whole string when rhs has no wildcard */
	SHQ_IEQ,					/* lower(col) = rhs */
	SHQ_IIN,					/* lower(col) = ANY(rhs) / lower(col) IN (...) */
	SHQ_ARR_OVERLAP,			/* col && rhs */
	SHQ_ARR_CONTAINS,			/* col @> rhs */
	SHQ_CARD,					/* cardinality(col) <op> rhs */
	SHQ_NE,						/* col <> rhs: a column the store compares by value, with a constant of the same kind */
	SHQ_NOTIN,					/* col <> ALL (rhs) / col NOT IN (...): a column the store compares by value */
	SHQ_RESIDUAL,				/* a clause of an aggregate's scan that the store does not decide: the heap does (never pushed by Sift Hybrid Scan, whose rows keep it as a qual) */
	SHQ_EXISTS,					/* a tenant EXISTS of an aggregate's scan: the heap decides it unless the key sets of every SHQ_KEYSET were taken by the store */
	SHQ_KEYSET					/* (col = ANY (rhs)) IS NOT UNKNOWN: a key set that skips what it misses, true of every row (hybrid_semi_plan.c) */
} SiftHybQualKind;

#endif							/* SIFT_HYBRID_QUALS_H */
