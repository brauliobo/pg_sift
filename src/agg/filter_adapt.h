#ifndef SIFT_FILTER_ADAPT_H
#define SIFT_FILTER_ADAPT_H
#include "core/host.h"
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
