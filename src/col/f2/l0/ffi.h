#ifndef SIFT_COL_F2_L0_FFI_H
#define SIFT_COL_F2_L0_FFI_H

#include "core/host.h"
#include "access/transam.h"
#include "storage/itemptr.h"
#include "utils/rel.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "core/spool.h"

/* The address is that of the root of the HOT chain the executor handed to aminsert: every version of the chain has the same indexed values */
typedef struct SiftL0HeapRef
{
	ItemPointerData ctid;
	uint16		flags;			/* SIFT_L0_HREF_*, bits 2..15 zero, never changed after the write */
	TransactionId xmin;			/* the inserter: the top transaction at the end of the transaction, the subtransaction when written inside it */
} SiftL0HeapRef;

StaticAssertDecl(sizeof(SiftL0HeapRef) == 12, "SiftL0HeapRef must be 12 bytes");
StaticAssertDecl(offsetof(SiftL0HeapRef, xmin) == 8, "SiftL0HeapRef.xmin is 4-byte aligned");

#define SIFT_L0_HEAPREF_CAP			((SIFT_PAGE_PAYLOAD - sizeof(SiftL0SlabPageData)) / sizeof(SiftL0HeapRef))
#define SIFT_L0_HEAPREF_MAX_PAGES	16		/* 16 pages of 676 rows: soft page cap for batch appends and async flush trigger */
#define SIFT_L0_HEAPREF_HARD_PAGES	64		/* hard back-pressure page ceiling for cold OLTP href chains before inline flush */
#define SIFT_L0_HEAPREF_HARD_ROWS	(8 * SIFT_L0_SLAB_FLUSH_ROWS)	/* 32768 rows: hard back-pressure row ceiling for cold OLTP href chains */

StaticAssertDecl(SIFT_L0_HEAPREF_CAP == 676, "a page holds 676 references");
StaticAssertDecl(SIFT_L0_HEAPREF_CAP * sizeof(SiftL0HeapRef) == SIFT_PAGE_PAYLOAD - sizeof(SiftL0SlabPageData), "no byte is left over");
StaticAssertDecl(SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP >= SIFT_L0_SLAB_FLUSH_ROWS, "the chain holds the rows at which it is flushed");
StaticAssertDecl(SIFT_L0_HEAPREF_HARD_PAGES * SIFT_L0_HEAPREF_CAP >= SIFT_L0_HEAPREF_HARD_ROWS, "the hard page ceiling holds the hard row ceiling");
StaticAssertDecl(SIFT_L0_HEAPREF_HARD_PAGES <= SIFT_L0_SLAB_ADAPT_MAX_PAGES, "the hard page ceiling fits in the chain reader limit");

extern void sift_cdi_restore_updates(Relation index, SiftTxnStage *st);

extern void sift_stage_del_stream(SiftTxnStage *st, Snapshot snap, void (*emit) (void *, uint64 *, int), void *arg);

#endif
