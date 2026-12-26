/*
 * col/f1/ktab.h - the key table of a segment: for a leaf of key_columns, the distinct keys of the whole segment in ascending order,
 * the rows of each and, for SIFT_KTAB_MEAS integer leaves, their non-NULL count, exact sum, smallest and largest value: the histogram of the key (SiftCHistDim) of the
 * whole segment, so that `WHERE k = x` is a search of its keys, not a read of the cell lists of its units.
 */
#ifndef SIFT_COL_KTAB_H
#define SIFT_COL_KTAB_H

#include "col/f1/preagg/preagg.h"

#define SIFT_KTAB_MAX_GROUPS	16384	/* the keys of a leaf in a segment beyond which it has no table */
#define SIFT_KTAB_PERMILLE		30		/* the tables of a segment together take at most this share of its bytes */

typedef struct SiftCKtab SiftCKtab;

/* spec->ktn and ktm: the leaves of spec->set that get a table when option key_table is on, and the measures of each (the writer picks the same) */
extern void sift_ktab_spec(const SiftColSchema *s, SiftCPaggSpec *spec);

#endif
