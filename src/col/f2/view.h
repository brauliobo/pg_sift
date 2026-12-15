/*
 * col/f2/view.h - the values of a column of a granule as the arrays of a ColView (col/f2/sink/sink.h), for the scan of an index of format major 2.
 */
#ifndef SIFT_F2_VIEW_H
#define SIFT_F2_VIEW_H

#include "col/am.h"
#include "col/f2/sink/sink.h"
#include "col/granule/filter.h"
#include "core/par/arena.h"
#include "core/par/arena.h"

/*
 * The column c of a granule of n rows. A string column the sink asked for as codes (codes) is given as them when its chunk is a dictionary of the granule. rows (nrows of them, ascending, nrows <
 * SIFT_POINT_ROWS_MAX) are the only rows that will be read: only their values are made, and the arrays hold nothing for the others; NULL: every row. The lengths of the arrays of a group leaf are
 * made for every row and the leaf of their elements has a value for each element of the granule, so that a reader finds the elements of a row by the lengths before it.
 */
extern ColView sift_f2_decode_view(const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows);

/* Decodes only the specified element indices (ascending, < UINT16_MAX) of an element leaf into *cv, allocating *cv on first call. */
extern void sift_f2_decode_elem_view(const SiftColDef *d, const SiftGranuleView *v, int c, const uint16 *elems, int nelems, ColView *cv);

/* The same for a worker: every array of the view is in the arena (until the caller rewinds it), false with *err when the column cannot be decoded (col/granule/a.h).
 * memo: the strings the filters of the worker kept (col/granule/cfilt/str_simd.h), NULL for none */
extern bool sift_f2_decode_view_a(SiftArena *a, SiftErr *err, const SiftStrMemo *memo, const SiftColDef *d, const SiftGranuleView *v, int c, int n, bool codes, const uint16 *rows, int nrows, ColView *out);

/*
 * The rows (the elements) of the leaf of a path of a document that hold a value of a JSON type it could not store, or of a numeric leaf a number its typmod does not hold: their value is the
 * payload of their exception, which the view then has (xpay)
 */
extern void sift_f2_decode_payloads(const SiftGranuleView *v, int c, ColView *cv);

/* The rows of the n of a granule that have the key of leaf c (its chunk is opened once for all of them) */
extern bool *sift_f2_decode_keyp(const SiftGranuleView *v, int c, int n);

/* The value of row r of a numeric leaf that is NULL with a tag: the number of its payload, or NaN */
extern Datum sift_f2_view_numeric_exception(const ColView *cv, int r);

struct SiftRowBuf;
extern ColView sift_f2_rowbuf_view(const struct SiftRowBuf *rb, int col);

#endif							/* SIFT_F2_VIEW_H */
