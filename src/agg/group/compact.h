/*
 * agg/group/compact.h - the compact group table of Sift Aggregate: the groups of a set whose keys are fixed-width integers and whose aggregates are COUNT(*) and the COUNT, SUM and AVG of integer
 * columns of 32 bits or less (Q15, Q30, Q31, Q32, Q35). A slot is 16, 32 or 64 bytes (the key words, then the count of the rows, then one 64-bit sum for each SUM or AVG), so that finding a group and
 * updating it touch one cache line, where a slot of agg/ht/ht.h and its state block are two or three. The slot is empty when its count is 0. A batch hashes all its rows, then probes with the slot
 * of the row 16 ahead prefetched.
 *
 * The table is the set's only group table until something it cannot hold comes: a batch with a NULL argument, a budget that the table would pass, or a row count at which a sum could overflow. Its groups
 * then move to the group table of the set (group_compact_flush), which goes on alone and spills as it always did. A consumer that wants the best groups reads the table where it is (group_compact_each).
 */
#ifndef SIFT_AGG_GROUP_COMPACT_H
#define SIFT_AGG_GROUP_COMPACT_H

#include "agg/group/int.h"

/* fn on the states of each group of the table until it returns true (group_ht_any) */
extern bool group_compact_any(const SiftAggGroup *g, const AggSet *set, GroupAccFn fn);

#endif							/* SIFT_AGG_GROUP_COMPACT_H */
