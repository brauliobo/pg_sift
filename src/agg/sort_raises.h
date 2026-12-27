/*
 * agg/sort_raises.h - whether a sort, grouping, window or aggregate of a query may raise for its rows (agg/sort_raises.c)
 */
#ifndef SIFT_AGG_SORT_RAISES_H
#define SIFT_AGG_SORT_RAISES_H

#include "postgres.h"

#include "nodes/parsenodes.h"

/* A sort or grouping of expressions of tlist may raise: one of a type but a builtin scalar one (a record, array or range compares its members by their own operators), or by a user's operator */
extern bool agg_sort_raises(List *clauses, List *tlist);
/* The aggregate may raise for its rows: by its function, its order or a numeric sum whose column has no bounded precision */
extern bool agg_aggref_raises(const Aggref *a);
/* A window frame offset may raise: any but a constant ROWS or GROUPS count of 0 or more (a NULL, a negative count, a RANGE offset NaN or negative) */
extern bool agg_window_frame_raises(int frameOptions, const Node *startOffset, const Node *endOffset);

#endif
