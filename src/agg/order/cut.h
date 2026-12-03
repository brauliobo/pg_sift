/*
 * agg/order/cut.h - the first inputs of an array_agg(.. ORDER BY ..) of the scan that a statement reads
 *
 * A query that reads an ordered array_agg only as a slice a[1:n] or an element a[n] (one dimension, constant bounds) reads its first n elements: the groups of the scan put only the
 * first n inputs of the sort through the transition function. The window rewrite of agg/order/latest.c asks for the rows of rank <= n (the n best and every input that ties with the
 * n-th) or of dense_rank <= n (the inputs of the n best values of the sort keys) of its arrays, which it reads whole. The cut travels in the parse location of the Aggref, which nothing
 * reads once the statement is parsed: a location of -2 or less is a cut (parse locations are -1 or more).
 */
#ifndef SIFT_AGG_ORDER_CUT_H
#define SIFT_AGG_ORDER_CUT_H

#include "postgres.h"

#include "lib/stringinfo.h"
#include "nodes/primnodes.h"

typedef enum SiftCutKind
{
	SIFT_CUT_NONE,
	SIFT_CUT_ROWS,				/* the first n inputs */
	SIFT_CUT_RANK,				/* the inputs of rank <= n */
	SIFT_CUT_DENSE				/* the inputs of dense_rank <= n */
} SiftCutKind;

/* the largest n a cut carries in the parse location of its Aggref: past it the rewrite leaves the window to the plan */
#define SIFT_CUT_MAX		(PG_INT32_MAX >> 3)
/* rank and dense_rank cuts go up to this n: past it the rewrite leaves the window to the plan */
#define SIFT_CUT_RANK_MAX	1000

typedef struct SiftCut
{
	SiftCutKind kind;
	int32		n;
} SiftCut;

/* the cut a carries */
extern SiftCut sift_agg_cut_of(const Aggref *a);
/* a carries the cut */
extern void sift_agg_cut_mark(Aggref *a, SiftCut cut);
/* the aggregates of exprs and having the statement reads only as slices, as copies that carry their cut */
extern List *sift_agg_slice_cuts(Node *exprs, Node *having);
/* the copy of cuts that is a, or a itself */
extern Aggref *sift_agg_cut_find(List *cuts, Aggref *a);
/* the cut as EXPLAIN shows it after the aggregate: [1:n], [rank <= n], [dense_rank <= n] */
extern void sift_agg_cut_desc(StringInfo buf, const Aggref *a);

#endif							/* SIFT_AGG_ORDER_CUT_H */
