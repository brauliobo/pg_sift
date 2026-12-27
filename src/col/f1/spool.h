/*
 * col/f1/spool.h - the entries of an order array that do not fit the memory a segment writer may take: (key, address) records kept in memory up to a bound, then on temp
 * files as sorted runs, read back in order by a merge. A segment holds its entries until its last unit is in, and the block of the order they make is built in one pass
 * over them in order, so the memory of the writer follows the bound and not the rows of the segment. Portable (core/host.h only: BufFile).
 */
#ifndef SIFT_COL_SPOOL_H
#define SIFT_COL_SPOOL_H

#include "core/host.h"

#define SIFT_ESET_ROWS		16384		/* the entries a set holds in memory before it writes a run (256 kB) */

#endif
