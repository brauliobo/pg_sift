#ifndef SIFT_COL_ORDER_BOUND_H
#define SIFT_COL_ORDER_BOUND_H

#include "col/f1/enc/enc.h"
#include "core/range.h"
#include "col/f1/seg/seg.h"

typedef struct OrderCtx
{
	const SiftColSchema *schema;
	const int  *leaf;
	int			nleaf;
} OrderCtx;

/*
 * A bound of the key range: the leaves of the order up to SIFT_BOUND_COMPS (a leaf it does not set is the lowest key) and, when has_tid, the address that splits one key. The bounds of the slices
 * of a merge and of the head of a unit are the first two leaves, from the zone of a unit (no row is decoded to take them); those of a window are the lower bound of a partition, exact
 */
typedef struct BoundKey
{
	int64		k[SIFT_BOUND_COMPS];
	bool		nul[SIFT_BOUND_COMPS];
	bool		has_tid;
	uint64		tid;
	uint32		rows;			/* the rows of the unit the point stands for, a share of the points of the unit */
} BoundKey;

/* The bound of the least live row of a segment cut by a key, or of its greatest (the leaves of its cut and, up to SIFT_BOUND_COMPS of them, the address): false when it has none or records no cut */
extern bool sift_colk_segment_bound(SiftColSegment *seg, bool last, SiftBound *out);
/* Do the live rows of the segment lie from lo (NULL: no start) up to below hi (NULL: no end; at hi for a key of more leaves than a bound holds)? */
extern bool sift_colk_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi);
/* The first unit of seg that may hold a row at or above lo */
extern uint32 sift_colk_first_unit(const OrderCtx *ctx, SiftColSegment *seg, const BoundKey *lo);
/* A bound the rows of unit u of seg do not go below, from its zones */
extern void sift_colk_unit_head(const OrderCtx *ctx, SiftColSegment *seg, uint32 u, BoundKey *bk);
/* The sorted points that cut the rows of nseg segments into slices, in *n, and the bound before slice j of nslices (the point at j / nslices of the rows) */
extern BoundKey *sift_colk_slice_bounds(const OrderCtx *ctx, SiftColSegment *const *seg, int nseg, uint64 *n);

#ifdef SIFT_TESTING
extern int64 sift_test_cut_sort_rows;	/* sift._test_col_cut_sorts(): the rows the merges of this backend sorted by a sort, and the kB of temporary files it used */
extern int64 sift_test_cut_sort_disk_kb;
extern int64 sift_test_cut_sort_cut;	/* ... and the rows of an input a window of the merge cut, which the sort did not take */
#endif

#endif	/* SIFT_COL_ORDER_BOUND_H */
