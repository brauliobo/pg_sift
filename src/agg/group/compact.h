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

/* Whether the set will have a compact table: it has the keys and the aggregates one holds, and the groups the planner expects fit the memory they may take (until the scan says otherwise) */
extern bool group_compact_eligible(const SiftAggGroup *g, const AggSet *set);
/* The rows of a batch of a set into its compact table (made with the first batch when the set fits); false when it cannot take them, with its groups moved to the group table: the caller goes on there */
extern bool group_compact_batch(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
/* The groups of the table into the group table of the set, and no compact table again */
extern void group_compact_flush(SiftAggGroup *g, AggSet *set);
extern void group_compact_absorb(AggSet *into, const AggSet *from);
/* The count of the distinct values of the COUNT(DISTINCT) number dk (AggSet.dict, SiftAggGroup.dagg) of the group gid, when the scan ends */
extern void group_compact_dist(AggSet *set, int dk, uint32 gid, uint64 count);
/* The key of group gid as the bytes its COUNT(DISTINCT) pairs name it by (valid until the next call), and the flush the table is to have when the batch in hand is done */
extern void group_compact_rowkey(AggSet *set, uint32 gid, AggRowKey *rk);
extern void group_compact_defer_flush(AggSet *set);
extern uint64 group_compact_bytes(const AggSet *set);
extern void group_compact_free(AggSet *set);

/* A group of the table: its slot, in words */
typedef void (*AggCompactFn) (void *arg, const uint64 *slot);
extern void group_compact_each(const AggSet *set, AggCompactFn fn, void *arg);
extern const AggAcc *group_compact_next(SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull);
/* The rows of the group of a slot */
extern uint64 group_compact_count(const AggSet *set, const uint64 *slot);
/* The state of each aggregate (g->spec->naggs of them) of the group of a slot, as the group table would hold it */
extern void group_compact_acc(const SiftAggGroup *g, const AggSet *set, const uint64 *slot, AggAcc *acc);
/* The Datums of the key columns of the group of a slot whose bit of want is set (as group_key_datums) */
extern void group_compact_key_datums(const SiftAggGroup *g, const AggSet *set, const uint64 *slot, Datum *values, bool *isnull, uint32 want);

/* Vectorized per-group folding over SiftAggGroup and SiftCompact slots via sift_aggk->*_gid_* kernels */
extern void group_gid_fold_slice(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *argvec);
extern void group_compact_gid_fold(struct SiftCompact *c, SiftAggGroup *g, uint64 *const *cslots, uint16 n, SiftVec *const *argvec);

#endif							/* SIFT_AGG_GROUP_COMPACT_H */
