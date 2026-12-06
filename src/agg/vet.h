/*
 * agg/vet.h - the rows of a batch against the heap: a row of the index may be a version the heap does not show to the snapshot, so the rows of a page the visibility map has all-visible are kept
 * and every other is fetched (table_index_fetch_tuple), and a row the fetch does not find is dropped from the batch.
 */
#ifndef SIFT_AGG_VET_H
#define SIFT_AGG_VET_H

#include "postgres.h"

#include "access/relscan.h"
#include "executor/tuptable.h"
#include "storage/buf.h"

#include "agg/engine.h"

typedef struct SiftAggVet
{
	Relation	heap;
	Snapshot	snap;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;		/* the row the last fetch found */
	Buffer		vmbuf;
	BlockNumber vm_blk;
	bool		vm_visible;
	FullTransactionId heard_xmin;	/* valid: the index was told of every delete the snapshot sees, and the xmin of the snapshot */
	SiftAggScanStats *stats;
	bool		(*vm_trusted) (void *arg);	/* asked after the map was read: whether what it said of the rows holds (NULL: always) */
	void	   *vm_arg;
} SiftAggVet;

extern void sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats);
/* The map is trusted for the rows of a batch only when trusted(arg) says so after it was read: else every row is fetched */
extern void sift_agg_vet_fence(SiftAggVet *v, bool (*trusted) (void *arg), void *arg);
extern void sift_agg_vet_end(SiftAggVet *v);
/* bs->mask holds the n rows to keep if the heap shows them, at tid[off + r] (none is looked at when why is SIFT_VET_NONE: the page of every row is all-visible): the others are cleared; sets the counts of bs. Returns the rows left */
extern uint16 sift_agg_vet_mask(SiftAggVet *v, const uint64 *tid, int off, SiftVetWhy why, int n, SiftBatchSel *bs);

/* Why the rows of a batch of a part (of_part) or of a write buffer slab are checked: none when visible */
static inline SiftVetWhy
sift_agg_vet_why(bool visible, bool of_part)
{
	return visible ? SIFT_VET_NONE : of_part ? SIFT_VET_UNSETTLED : SIFT_VET_L0_SLAB;
}
/* Clears the rows of bs whose heap row's ctid is not in the keys [lo, hi) (block << 16 | offset): the index holds the address of the root of a HOT chain, and the ctid is the visible version's, on the same page, so the rows of the blocks between those of lo and of hi pass and the rows of those two are fetched; a row the snapshot does not see is cleared. Without a heap (a sift_table) the TID is the row's ctid */
extern uint16 sift_agg_tid_mask(SiftAggVet *v, uint64 lo, uint64 hi, const uint64 *tid, int off, int n, SiftBatchSel *bs);
/* The heap row at the address into slot through fetch; false when the snapshot does not see it */
extern bool sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr);
/* The heap row at the address into v->slot; false when the snapshot does not see it */
extern bool sift_agg_vet_fetch(SiftAggVet *v, uint64 addr);

#endif							/* SIFT_AGG_VET_H */
