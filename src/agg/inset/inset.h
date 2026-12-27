#ifndef SIFT_AGG_INSET_INSET_H
#define SIFT_AGG_INSET_INSET_H
#include "postgres.h"
#include "agg/vec.h"
typedef struct SiftAggInSet
{
	int			slot;			/* the column of the input */
	int			n;				/* the distinct values */
	const int64 *vals;			/* ... ascending */
	int64		vmin;			/* vals[0] and vals[n - 1] (n = 0: an empty range) */
	int64		vmax;
	/* a set of more than SIFT_AGG_INSET_PLAIN values: a blocked bloom filter of at most 16 KB, the cache of a core, in front of a table of the values */
	uint64	   *bloom;			/* 2 bits of one word a value */
	uint32		bloom_mask;		/* the words - 1 */
	int64	   *table;			/* open-addressed, a half full at most; SIFT_AGG_INSET_EMPTY marks a free slot */
	uint32		table_mask;
	bool		has_empty;		/* the value that marks a free slot is in the set */
} SiftAggInSet;
extern void sift_agg_inset_index(MemoryContext keep, SiftAggInSet *s);
extern uint16 sift_agg_inset_filter(const SiftAggInSet *s, const SiftVec *col, uint16 n, uint64 *out, uint16 left);
#endif							/* SIFT_AGG_INSET_INSET_H */
