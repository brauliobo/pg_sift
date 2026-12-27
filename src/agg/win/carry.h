/*
 * agg/win/carry.h - the columns a window row gives back, taken from the batch the row was read in.
 *
 * The window node gives each row its columns of the table (the Vars of its target list) and fetches them from the heap by the tag of the row: a heap fetch of 300 ns for a row the scan
 * has already decoded. The carry keeps those columns of the rows of every batch the engine reads (integers, dates, timestamps and float8, which a batch holds as the heap does) under
 * the tag of the row, and gives them back, once, when the engine emits the row. A row that is not in it (the carry holds at most max_bytes: the rows past that, or one a Top-K left
 * unread, are not kept) is fetched from the heap as before.
 */
#ifndef SIFT_AGG_WIN_CARRY_H
#define SIFT_AGG_WIN_CARRY_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/vexpr.h"

typedef struct SiftWinCarrySpec
{
	int			nvars;
	int			*slot;	/* the column of the batch of each variable */
	Oid			*typid;
	uint64		max_bytes;
} SiftWinCarrySpec;

typedef struct SiftWinCarry SiftWinCarry;

/* the rows of the batch that pass its mask, under their tags */
extern void sift_win_carry_put(SiftWinCarry *c, const SiftAggBatch *b);

#endif							/* SIFT_AGG_WIN_CARRY_H */
