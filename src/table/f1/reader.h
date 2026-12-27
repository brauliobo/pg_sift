/*
 * table/f1/reader.h - the state of the table reader (f1_tbl_reader*.c), which the aggregate engine's source of a sift_table starts with
 */
#ifndef SIFT_TABLE_F1_F1_TBL_READER_H
#define SIFT_TABLE_F1_F1_TBL_READER_H

#include "col/f1/src_sel.h"
#include "col/f1/src_zone.h"
#include "col/f1/reader.h"
#include "table/f1/table.h"

/* The source of one column layout */
typedef struct TblPart
{
	SiftColSource *src;
	const SiftColSchema *schema;
	int		   *col;			/* [nleaves] the leaf of this schema that holds layout leaf i, -1 when it has none (a column added later) */
	int		   *leaf_of_col;	/* [schema->ncols] the layout leaf a leaf of this schema holds, -1 when the table dropped it */
	SiftColUnit unit;			/* the head of this source's units, valid when have */
	bool		have;
	SiftSrcZoneTests zones;		/* the zone tests of the prune entries of the last begin, on this schema's leaves */
} TblPart;

extern SiftSrcLayout *sift_f1_tbl_layout(Relation rel);
extern void sift_f1_tbl_stats(Relation rel, SiftSrcStats *st);
extern void sift_f1_tbl_preagg(Relation rel, SiftSrcPreagg *pa);

extern void sift_f1_tbl_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
extern bool sift_f1_tbl_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
extern bool sift_f1_tbl_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);

#endif							/* SIFT_TABLE_F1_F1_TBL_READER_H */
