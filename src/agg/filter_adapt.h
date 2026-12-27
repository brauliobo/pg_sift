/*
 * agg/filter_adapt.h - the order in which a scan tests the conjuncts of its filter, learned while it runs. The planner knows the share of rows one predicate passes and little of two that
 * are correlated, of a pattern, or of an IN list; a scan that runs first the conjunct that rules out the most rows for the least work reads fewer chunks and tests fewer rows.
 *
 * Each conjunct keeps, smoothed over the granules (an EWMA), the share of its input rows it passed, the nanoseconds it took for each of them, and the bytes of its column that a row costs to read.
 * Its rank is (cpu + w_io * io) / max(0.01, 1 - pass), with w_io for a warm or a cold read, and the order is that of ascending rank. Before a granule has taught anything the ranks come from what the
 * part says of its columns (col/f2/stats.h), so the order is a good one from granule 0.
 *
 *   - a conjunct changes places with its neighbour only when it is at least 15% better (hysteresis), and only at the 4th granule and every 16th after it;
 *   - a conjunct on a column that an earlier one reads is charged no read, so conjuncts of one column cluster;
 *   - a conjunct that can raise an error (barrier_group >= 1: a division, a cast, a pattern, a function that is not leakproof) never changes place with any other: the free conjuncts keep to the
 *     side of it they were on, so that the errors a query raises are those of the order it was written in;
 *   - every 64th granule the conjunct furthest from the front of its group goes first, to learn its share of all the rows again (a share only seen behind others drifts);
 */
#ifndef SIFT_FILTER_ADAPT_H
#define SIFT_FILTER_ADAPT_H

#include "core/host.h"

typedef enum SiftCostClass
{
	SIFT_CC_CONST,				/* key present, all null, constant */
	SIFT_CC_BOOL_BITS,
	SIFT_CC_RLE,
	SIFT_CC_DICT_BITSET,		/* a dictionary code tested in a set of the codes that pass; a frame of reference of bits */
	SIFT_CC_DELTA,
	SIFT_CC_NUM64,				/* a decimal float and a number held as 64 bits */
	SIFT_CC_FSST,
	SIFT_CC_DIM_SEMI,
	SIFT_CC_STR_BLOCK			/* a string tested by its bytes, a regular expression */
} SiftCostClass;

typedef struct SiftConjunctInit
{
	int			col;			/* the column it reads: conjuncts of one column share the read */
	uint8		barrier_group;	/* 0: it cannot raise an error; 1 and up: it can, and keeps its place */
	double		pass_prior;		/* the share of rows expected to pass */
	double		cpu_ns_row;
	double		io_bytes_row;	/* bytes of the column's chunk for each row of a granule */
} SiftConjunctInit;

typedef struct SiftConjunctState
{
	int			col;
	uint8		barrier_group;
	bool		seen;
	bool		seen_cpu;
	double		pass;			/* smoothed share of input rows passed */
	double		cpu;			/* smoothed ns per input row */
	double		io;				/* smoothed bytes of the chunk per row of the granule */
	uint64		total_rows_in;
	uint64		total_rows_out;
	uint64		total_skipped;	/* granules in which it was not reached: an earlier conjunct left no row */
} SiftConjunctState;

typedef struct SiftAdaptiveFilter
{
	int			n;
	bool		io_cold;
	int		   *order;	/* the order the conjuncts are in */
	int		   *cur;	/* the order of the granule being scanned: order, with the conjunct being explored first in its group */
	int		   *seg_start;	/* of each position the first and the end of the group of conjuncts that may trade places with it */
	int		   *seg_end;
	int			explore_cursor;
	int			explore_slot;	/* -1: none */
	uint32		granules_seen;
	uint32		n_reorders;
	uint32		window;			/* a bit for each of the last SIFT_AFILT_WINDOW granules: 1 where a row survived every conjunct */
	SiftConjunctState *st;
} SiftAdaptiveFilter;

#endif							/* SIFT_FILTER_ADAPT_H */
