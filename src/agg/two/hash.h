/*
 * agg/two/hash.h - the rows of the spine of a two-level aggregate (agg/two/spine.c), hashed on their side of the equalities of the join: each cell finds the rows it equals, and
 * the rows of a LEFT JOIN no cell matched are read once all the cells are in.
 */
#ifndef SIFT_AGG_TWO_HASH_H
#define SIFT_AGG_TWO_HASH_H

#include "postgres.h"

#include "executor/tuptable.h"
#include "nodes/execnodes.h"

typedef struct TwoHash TwoHash;
typedef void (*SiftTwoPairFn) (void *arg, TupleTableSlot *cell, TupleTableSlot *spine);

/* the hash of the rows of dim (PlanState) under cx, of the plan's equalities (an element of dims_list); econtext evaluates the keys, cell over scantuple and dim over outertuple */
extern TwoHash *sift_two_hash_new(List *dim, PlanState *ps, ExprContext *econtext, MemoryContext cx, bool allow_spill);
extern void sift_two_hash_close(TwoHash *h);
extern bool sift_two_hash_left(const TwoHash *h);
extern bool sift_two_hash_spilled(const TwoHash *h);
extern bool sift_two_hash_unique_keys(const TwoHash *h);
extern bool sift_two_hash_unique_for_exprs(TwoHash *h, List *exprs, const Oid *colls);
extern int64 sift_two_hash_nrows(const TwoHash *h);
extern int sift_two_hash_nkeys(const TwoHash *h);
extern bool sift_two_hash_has_match(const TwoHash *h);
extern bool sift_two_hash_null_safe(const TwoHash *h, int k);
extern Oid sift_two_hash_spine_typid(const TwoHash *h, int k);
extern Oid sift_two_hash_collid(const TwoHash *h, int k);
extern TupleTableSlot *sift_two_hash_row_at(TwoHash *h, int64 idx, const Datum **keys_out, const bool **nulls_out);
extern void sift_two_hash_mark_matched(TwoHash *h, int64 idx);
extern void sift_two_hash_put_cell(TwoHash *h, TupleTableSlot *cell);
extern void sift_two_hash_join_spilled(TwoHash *h, TupleDesc cell_desc, SiftTwoPairFn emit, void *arg);
/* the rows the cell equals and the other conditions of the join hold for, one at a time into the spine's slot (NULL after the last) */
extern void sift_two_hash_probe(TwoHash *h, TupleTableSlot *cell);
extern TupleTableSlot *sift_two_hash_next(TwoHash *h);
extern uint32 sift_two_hash_collect(TwoHash *h, int64 **rows, uint32 *n_io, uint32 *cap_io, MemoryContext cx);
extern TupleTableSlot *sift_two_hash_slot_at(TwoHash *h, int64 row);
/* the rows no cell matched, one at a time */
extern TupleTableSlot *sift_two_hash_unmatched(TwoHash *h);

#endif							/* SIFT_AGG_TWO_HASH_H */
