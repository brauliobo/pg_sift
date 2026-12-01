/*
 * col/f2/heap_probe.h - which entries of an index the heap has no live version for (the validation pass of CREATE INDEX CONCURRENTLY, col/f2/write.c)
 */
#ifndef SIFT_COL_F2_HEAP_PROBE_H
#define SIFT_COL_F2_HEAP_PROBE_H

#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/del/pend.h"
#include "core/granule_rows.h"

#define SIFT_PROBE_ROW_BITS		13
#define SIFT_PROBE_ROW_MASK		((UINT32_C(1) << SIFT_PROBE_ROW_BITS) - 1)
#define SIFT_PROBE_GRAN_CAP		((UINT32_C(1) << (32 - SIFT_PROBE_ROW_BITS)) - 1)
#define SIFT_PROBE_NO_LOC		UINT32_MAX

StaticAssertDecl(SIFT_GRANULE_ROWS <= (1 << SIFT_PROBE_ROW_BITS), "granule row index fits 13 bits");

/* Cross-partition validation probe candidate carrying its exact (part_slot, p_idx, granule, row) for O(1) delete marking */
typedef struct SiftProbeEntry
{
	uint64		tid;			/* (blk << 16) | offnum — radix sort key */
	uint16		part_slot;		/* partition slot in current batch */
	uint16		p_idx;			/* part index inside partition (or UINT16_MAX) */
	uint32		gran_row;		/* (granule_id << 13) | (row_idx & 0x1FFF), or SIFT_PROBE_NO_LOC */
} SiftProbeEntry;

StaticAssertDecl(sizeof(SiftProbeEntry) == 16, "SiftProbeEntry must be 16 bytes");

typedef struct SiftProbeDeadHit
{
	uint16		part_slot;
	uint16		p_idx;
	uint32		gran_row;
	SiftPendDelRec rec;
} SiftProbeDeadHit;

typedef void (*SiftHeapProbeDeadBatch) (void *arg, const SiftProbeDeadHit *hits, int nhits);

typedef struct SiftHeapProbe
{
	Relation	heap;
	TransactionId oldest;
	MemoryContext cx;
	BlockNumber vm_heap_blocks;
	BlockNumber cached_blocks;
	uint8	   *visible;
	SiftProbeEntry *entries;
	int			nentries;
	int			max_entries;
#ifdef SIFT_TESTING
	uint64		vm_pages;
	uint64		heap_pages;
	uint64		batches;
	uint64		tids_offered;
	uint64		tids_vm_skipped;
	uint64		tids_probed;
	uint64		dead_found;
	uint64		vm_overflow_skips;
#endif
} SiftHeapProbe;

extern void sift_heap_probe_begin(SiftHeapProbe *pr, Relation heap);
extern void sift_heap_probe_end(SiftHeapProbe *pr);
extern void sift_heap_probe_add(SiftHeapProbe *pr, uint64 tid, uint16 part_slot, uint16 p_idx, uint32 gran_row,
								SiftHeapProbeDeadBatch apply, void *arg);
extern void sift_heap_probe_flush(SiftHeapProbe *pr, SiftHeapProbeDeadBatch apply, void *arg);

#endif							/* SIFT_COL_F2_HEAP_PROBE_H */
