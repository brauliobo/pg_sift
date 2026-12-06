/*
 * agg/group/rows.h - the groups of Sift Aggregate whose table has outgrown the memory and whose rows are cheaper to spill than their states: the states are slots and values in their arena (group_rows_cheaper),
 * or they cannot leave for the spill at all (a generic aggregate with no combine function, one that sorts its inputs, a statement with a set of no keys beside the sets of keys).
 *
 * The table is frozen: the groups it has keep their rows (the batch upserts make no group past the count it had: SiftSaltedHT.lock_at), and the rows of every other group go to the files of
 * 32 partitions by the hash of their keys, as the values of their vectors. When the scan has ended the groups of the table are returned, then the table is emptied for the rows of one partition
 * at a time, which it takes as the batches of a scan. A partition whose table fills up can freeze it and split the remaining rows again. When the retained states grow after freezing,
 * spill their states and drain the remaining row partitions into that spill before emitting groups.
 */
#ifndef SIFT_AGG_GROUP_ROWS_H
#define SIFT_AGG_GROUP_ROWS_H

#include "agg/group/int.h"

typedef struct AggRows AggRows;

/* the table cannot take more groups, and can send the rows of the others away */
extern bool group_can_freeze(const SiftAggGroup *g);
/* Spill rows when they take less space than the groups they would create. */
extern bool group_rows_cheaper(const SiftAggGroup *g);
extern void group_freeze(SiftAggGroup *g);
extern void group_rows_spill_if_grown(SiftAggGroup *g);
extern bool group_rows_sorting(const SiftAggGroup *g);
extern void group_rows_drain(SiftAggGroup *g);
/* the rows sel[0 .. n-1] of the batch whose slot (g->slots) is NULL go to the partitions; the others, with their slots, to the front: their number */
extern uint16 group_rows_split(SiftAggGroup *g, AggSet *set, SiftVec *const *keyvec, SiftVec *const *argvec, const uint64 *hash, uint16 n);
/* the table is emptied and takes the rows of the next partition, its groups final (false: no partition is left); a partition that spills takes the rows of all the partitions left, which are other groups */
extern bool group_rows_replay(SiftAggGroup *g);
/*
 * PostgreSQL folds every row before its first group: when an aggregate may raise for a row the table sent to the partitions (a generic one, a float sum or variance), every group of the table
 * and of the partitions is made, which raises, and held before the first leaves (false: the groups leave as they are made, group_tables_next). values and isnull take the groups as they are made
 */
extern bool group_rows_hold(SiftAggGroup *g, Datum *values, bool *isnull);
extern bool group_rows_held_next(SiftAggGroup *g, Datum *values, bool *isnull);
extern void group_rows_free(SiftAggGroup *g);
/* the rows sent to the partitions and their bytes, added to *puts and *bytes */
extern void group_rows_stats(const SiftAggGroup *g, uint64 *puts, uint64 *bytes);

#endif							/* SIFT_AGG_GROUP_ROWS_H */
