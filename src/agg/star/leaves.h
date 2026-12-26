/*
 * agg/star/leaves.h - the rows of a dimension of a star join read from the leaves of a sift_col index (or sift_table) instead of from its heap.
 *
 * The plan of a dimension that is a scan of a table (sequential, index, index-only or bitmap heap scan) reads rows from its heap or index, then tests the conditions of the scan and
 * computes its columns. When a sift_col index of the table (or the sift_table itself) holds every column the scan reads as values its format decodes (SiftStoreOps.open, of either format),
 * the same rows come from the batches of that source with the non-raising, non-volatile conditions of the scan pushed to SiftAggVexpr: each surviving row gets a tuple of the columns,
 * residual conditions are tested, and the columns of the scan are projected. Any other plan, or a table no such source covers, is read through its plan.
 */
#ifndef SIFT_AGG_STAR_LEAVES_H
#define SIFT_AGG_STAR_LEAVES_H

#include "postgres.h"

#include "executor/executor.h"

typedef struct SiftAggDimLeaves SiftAggDimLeaves;

#endif							/* SIFT_AGG_STAR_LEAVES_H */
