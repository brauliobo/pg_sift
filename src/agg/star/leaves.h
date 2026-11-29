/*
 * agg/star/leaves.h - the rows of a dimension of a star join read from the leaves of a sift_col index of its table instead of from its heap.
 *
 * The plan of a dimension that is a plain scan of a table reads every row of the heap, then tests the conditions of the scan and computes its columns. When an index of the table holds every
 * column the scan reads as values its format decodes (SiftStoreOps.open, of either format), the same rows come from the batches of that index: each row the index shows to the snapshot
 * gets a tuple of the columns, and the conditions and the columns of the scan are those of its plan. Any other plan, or a table no such index covers, is read through its plan.
 */
#ifndef SIFT_AGG_STAR_LEAVES_H
#define SIFT_AGG_STAR_LEAVES_H

#include "postgres.h"

#include "executor/executor.h"

typedef struct SiftAggDimLeaves SiftAggDimLeaves;

/* The reader of the rows of the plan ps from the leaves of an index of its table, in cx; NULL when ps is not a plain scan of a table one of whose indexes holds every column it reads */
extern SiftAggDimLeaves *sift_agg_dim_leaves(PlanState *ps, MemoryContext cx);
/* The next row of the plan, as its tuple (valid until the next call); NULL at the end */
extern TupleTableSlot *sift_agg_dim_leaves_next(SiftAggDimLeaves *l);
/* The read is over: the next call starts from the first row again */
extern void sift_agg_dim_leaves_close(SiftAggDimLeaves *l);
/* The batches of the leaves the reads took so far */
extern uint64 sift_agg_dim_leaves_reads(const SiftAggDimLeaves *l);

#endif							/* SIFT_AGG_STAR_LEAVES_H */
