/*
 * agg/sort_raises.h - whether a sort, grouping, window or aggregate of a query may raise for its rows (agg/sort_raises.c)
 */
#ifndef SIFT_AGG_SORT_RAISES_H
#define SIFT_AGG_SORT_RAISES_H

#include "postgres.h"

#include "nodes/parsenodes.h"

/* A sort or grouping of expressions of tlist may raise: one of a type but a builtin scalar one (a record, array or range compares its members by their own operators), or by a user's operator */
extern bool agg_sort_raises(List *clauses, List *tlist);
/* The cast through text c may raise: any but one to text of a builtin scalar type, or to date from NULL / strict ISO YYYY-MM-DD constants */
extern bool agg_cast_raises(const CoerceViaIO *c);
/* An aggregate or window function of fid may raise for its input */
extern bool agg_fn_raises(Oid fid);
/* The aggregate may raise for its rows: by its function, its order or a numeric sum whose column has no bounded precision */
extern bool agg_aggref_raises(const Aggref *a);
/* True if the aggregate's transition function (per-row folding) or order may raise; numeric sum/avg only overflow in finalfn. */
extern bool agg_aggref_trans_raises(const Aggref *a);
/* The window function may raise for its input: json_agg on a safe JSON value type, or agg_fn_raises(winfnoid) */
extern bool agg_winfunc_raises(const WindowFunc *w);
/* A window frame offset may raise: any but a constant ROWS or GROUPS count of 0 or more (a NULL, a negative count, a RANGE offset NaN or negative) */
extern bool agg_window_frame_raises(int frameOptions, const Node *startOffset, const Node *endOffset);
/* A window, grouping, DISTINCT, ORDER BY or set operation of the query may raise: by its comparison, or a frame offset out of range */
extern bool agg_query_sorts_raise(const Query *q);

#endif
