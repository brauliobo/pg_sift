/*
 * agg/batch.h - the active rows of a SiftBatchSel as a loop: its selection vector when it has one, every row when all are active, else the set bits of its mask, in increasing row order.
 */
#ifndef SIFT_AGG_BATCH_H
#define SIFT_AGG_BATCH_H

#include "core/host.h"

#include "agg/vec.h"

typedef struct SiftBatchIter
{
	const SiftBatchSel *bs;
	uint32		i;
	uint32		word;
	uint64		bits;
} SiftBatchIter;

static inline void
sift_batch_iter_init(SiftBatchIter *it, const SiftBatchSel *bs)
{
	it->bs = bs;
	it->i = 0;
	it->word = 0;
	it->bits = (bs->has_sel || bs->all_active) ? 0 : bs->mask[0];
}

static inline bool
sift_vec_valid_at(const SiftVec *v, uint32 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

/* the row holds a NaN: a numeric the scan keeps as scaled integers cannot, so valid says NULL and nan says which of those rows are not */
static inline bool
sift_vec_nan_at(const SiftVec *v, uint32 r)
{
	return v->nan != NULL && ((v->nan[r >> 6] >> (r & 63)) & 1);
}

/* what an operator that holds rows keeps of a cell besides its value: one byte (a NULL is 0 and a value 1, as valid says) */
enum
{
	SIFT_CELL_STATE_NULL,
	SIFT_CELL_STATE_VALUE,
	SIFT_CELL_STATE_NAN
};

static inline uint8
sift_vec_state_at(const SiftVec *v, uint32 r)
{
	return sift_vec_nan_at(v, r) ? SIFT_CELL_STATE_NAN : sift_vec_valid_at(v, r);
}

/* the bits of cell i of an output batch (valid and nan zeroed) for a state */
#endif							/* SIFT_AGG_BATCH_H */
