/*
 * col/f1/src_sel.h - the rows of a column unit that a match set keeps (docs/COL-SEARCH.md), and the reads of a unit into the vectors of the unit source.
 *
 * A source restricted to a match set (the select of a reader) hands out only the units that have a matching row, and in each unit only
 * those rows: a unit with few of them is returned compacted (nrow is the number of kept rows, the rows renumbered 0..nrow-1 in key
 * order, every leaf decoded for those rows only), a unit with many keeps its numbering and its liveness mask is the kept rows.
 */
#ifndef SIFT_COL_F1_SRC_SEL_H
#define SIFT_COL_F1_SRC_SEL_H

#include "col/col.h"
#include "core/filter.h"
#include "col/f1/src_exec.h"

typedef struct SiftSrcSel
{
	const SiftFilter *keep;		/* NULL: no restriction */
	bool		compact;		/* the current unit is compacted: by the match set, or narrowed to the rows the filters left */
	SiftColSel	sel;			/* the kept rows, in the numbering of the unit as stored */
	uint32		nrow;			/* rows of the unit as stored */
	int64		units_skipped;	/* units without a kept row */
	MemoryContext mcxt;
	uint32	   *idx;			/* compact: the ordinal, in the unit as stored, of each kept row */
	uint32		idxcap;
	Oid			heapoid;		/* the table whose plans an unexpected overflow value invalidates */
} SiftSrcSel;

extern void sift_srcsel_fill(SiftSrcSel *a, const SiftSrcLeaf *l, const SiftColVec *v, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec);
extern void sift_srcsel_read_lane(SiftSrcSel *a, const SiftColUnit *cu, int col, const SiftSrcLeaf *l, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec);

/* The caller's buffers of one leaf: room for cap values of any vector type, their null flags and overflow bits */
typedef struct SiftSrcLeafBuf
{
	size_t		cap;
	void	   *data;
	uint8	   *isnull;
	uint64	   *ovf;			/* the values the leaf cannot hold: the NaNs of a numeric leaf, the values of a path of another type */
} SiftSrcLeafBuf;

#endif							/* SIFT_COL_F1_SRC_SEL_H */
