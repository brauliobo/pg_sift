/*
 * col/f2/heap_probe.h - which entries of an index the heap has no live version for (the validation pass of CREATE INDEX CONCURRENTLY, col/f2/write.c)
 */
#ifndef SIFT_COL_F2_HEAP_PROBE_H
#define SIFT_COL_F2_HEAP_PROBE_H

#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/del/pend.h"

typedef void (*SiftHeapProbeDead) (void *arg, SiftPendDelRec rec);

typedef struct SiftHeapProbe
{
	Relation	heap;
	TransactionId oldest;
	MemoryContext cx;
	BlockNumber vm_heap_blocks;
	BlockNumber cached_blocks;
	uint8	   *visible;
	uint64	   *tids;
	int			ntids;
	int			max_tids;
#ifdef SIFT_TESTING
	uint64		vm_pages;
	uint64		heap_pages;
	uint64		batches;
#endif
} SiftHeapProbe;

extern void sift_heap_probe_begin(SiftHeapProbe *pr, Relation heap);
extern void sift_heap_probe_end(SiftHeapProbe *pr);
extern void sift_heap_probe_add(SiftHeapProbe *pr, uint64 tid, SiftHeapProbeDead record, void *arg);
extern void sift_heap_probe_flush(SiftHeapProbe *pr, SiftHeapProbeDead record, void *arg);

#endif							/* SIFT_COL_F2_HEAP_PROBE_H */
