/*
 * col/f2/col_delta/diff.h - what an UPDATE of a heap row changed of the entries of a sift_col index, found from the two versions of the row: the attributes of the index
 * whose value differs (a TOAST pointer is compared as the pointer, a document is not read), whether the row left or entered a partial index, which leaves of the changed attributes differ
 * (only those are shredded, old and new), and whether the change may be a patch of the column delta chain (SIFT_PT_COL_DELTA) instead of a tombstone and a new row.
 *
 * Equal here is "the same bytes": a value that is equal but not the same bytes is reported changed, which costs a patch the equal leaves of would have saved and never a wrong result.
 */
#ifndef SIFT_COL_F2_COL_DIFF_H
#define SIFT_COL_F2_COL_DIFF_H

#include "postgres.h"

#include "col/f2/rowbuf/rowbuf.h"

#define SIFT_F2_DIFF_MAX_LEAVES		9	/* maximum changed leaves captured by SiftF2LeafDiff before rejecting the diff */

/* What the update did to the row's membership of a partial index */
typedef enum SiftF2PredMove
{
	SIFT_PRED_NEITHER,			/* in neither version: not in the index, nothing to do */
	SIFT_PRED_ENTERED,			/* only the new version: the new entry is the one aminsert wrote, the old version had none */
	SIFT_PRED_EXITED,			/* only the old version: its entry ends, aminsert wrote none */
	SIFT_PRED_BOTH				/* in both: the columns are compared */
} SiftF2PredMove;

/* ---- the leaves of the changed attributes ---- */

/* A cell the same as another: the same null and tag, and for a value the same integer, float bits or string bytes; a cell with a payload is the same only as one with the same payload */

/* ---- admission ---- */

#ifndef SIFT_S49_STANDALONE
#include "access/htup.h"
#include "catalog/index.h"
#include "executor/executor.h"

#include "col/f2/f2.h"

/* What the tuples of an update are read with: the index, its table, and for an index that is not of plain columns the executor state its entries are formed in */
typedef struct SiftF2DiffEnv
{
	const SiftF2KeyRange *range;
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	bool		direct;			/* the columns of the index are columns of the table: no predicate, no expression */
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	ExprState  *pred;
	MemoryContext cx;			/* the strings of the cells of the result live here */
} SiftF2DiffEnv;

#endif

#endif							/* SIFT_COL_F2_COL_DIFF_H */
