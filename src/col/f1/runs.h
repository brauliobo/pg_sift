/*
 * col/f1/runs.h - the sorted run of a leaf in a unit: the ordinals of the rows of the unit in the order of the
 * leaf's key, so that ORDER BY .. LIMIT reads the first rows of each unit and not all of them.
 */
#ifndef SIFT_COL_RUNS_H
#define SIFT_COL_RUNS_H

#include "col/f1/preagg/preagg.h"

#define SIFT_CRUN_HDR		16
#define SIFT_CRUN_ORD		1		/* the ordinals, ascending by (key, ordinal) */
#define SIFT_CRUN_IDENT		2		/* the keys already ascend with the ordinals and no row is NULL or overflowed: no entries */
#define SIFT_CRUN_HEAD_MAX	32		/* the most entries of a run head at each end (column format minor 18) */
#define SIFT_CRUN_HEAD_ROWS	128		/* a unit gets a head of n / 128 entries at each end, at most SIFT_CRUN_HEAD_MAX: the head stays under 0.25% of a column of the unit */

typedef struct SiftCRun
{
	uint8		kind;
	uint8		width;			/* bytes of an entry: 1, 2 or 4 (ORD only) */
	uint32		n;				/* rows of the unit */
	uint32		nvals;			/* rows with a value: the first entries, then nnull NULL rows ascending, then the rows that overflowed ascending */
	uint32		nnull;
	uint8		heads;			/* H: the unit also stores its first and last H keys of the run with the heap addresses of their rows (0: none) */
} SiftCRun;

/* The key a row sorts by: the chunk's key, with -0 and +0 of a float the same key (PostgreSQL compares them equal) */
static inline int64
sift_crun_key(const SiftColDef *def, int64 key)
{
	return (def->store == SIFT_COLS_F4 || def->store == SIFT_COLS_F8) && key == -1 ? 0 : key;
}

#endif							/* SIFT_COL_RUNS_H */
