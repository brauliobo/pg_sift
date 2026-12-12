/*
 * col/f2/heap_probe.h - which entries of an index the heap has no live version for (the validation pass of CREATE INDEX CONCURRENTLY, col/f2/write.c)
 */
#ifndef SIFT_COL_F2_HEAP_PROBE_H
#define SIFT_COL_F2_HEAP_PROBE_H

#include "postgres.h"

#include "access/htup_details.h"
#include "storage/bufpage.h"
#include "utils/rel.h"

#include "col/f2/del/pend.h"
#include "col/f2/vacuum/vm.h"
#include "core/granule_rows.h"

/* A validation probe candidate: the address of an index entry and the partition of the batch that holds it, whose delete resolves the address against the partition's current parts */
typedef struct SiftProbeEntry
{
	uint64		tid;			/* (blk << 16) | offnum */
	uint16		part_slot;		/* partition slot in current batch */
} SiftProbeEntry;

typedef struct SiftProbeDeadHit
{
	uint16		part_slot;
	SiftPendDelRec rec;
} SiftProbeDeadHit;

typedef void (*SiftHeapProbeDeadBatch) (void *arg, const SiftProbeDeadHit *hits, int nhits);

typedef struct SiftHeapProbe
{
	Relation	heap;
	bool		sift_table;		/* sift_table: the address is a virtual block */
	TransactionId oldest;
	MemoryContext cx;
	BlockNumber vm_heap_blocks;
	SiftVmDirtySet vm;
	SiftProbeEntry *entries;
	struct Tuplesortstate *ordered;
	uint64	   *packed;
	int			npacked;
	int			max_packed;
	SiftHeapProbeDeadBatch apply;
	void	   *apply_arg;
	bool		ordered_pending;
	int			max_entries;
#ifdef SIFT_TESTING
	uint64		vm_pages_start;
	uint64		heap_pages;
	uint64		batches;
	uint64		tids_offered;
	uint64		tids_vm_skipped;
	uint64		tids_probed;
	uint64		dead_found;
	uint64		vm_overflow_skips;
#endif
} SiftHeapProbe;

/*
 * The versions of a HOT chain from its root (an index entry's address) on a page the caller holds locked, first to last: a redirect is followed, and the chain ends at a version that no HOT
 * update followed or whose inserter is not the deleter of the one before (its slot was reused). off: the offset of the version last returned.
 */
typedef struct SiftHotWalk
{
	Page		page;
	OffsetNumber off;
	OffsetNumber next;
	TransactionId prior;
	int			hops;
} SiftHotWalk;

extern void sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root);
extern HeapTupleHeader sift_hot_walk_next(SiftHotWalk *w);

extern bool sift_heap_probe_ended(Relation heap, uint64 tid, TransactionId *xmin, CommandId *cmin, SiftPendDelRec *del);
extern void sift_heap_probe_begin(SiftHeapProbe *pr, Relation heap, bool skip_visible, SiftHeapProbeDeadBatch apply, void *arg);
extern void sift_heap_probe_end(SiftHeapProbe *pr);
extern void sift_heap_probe_add(SiftHeapProbe *pr, uint64 tid, uint16 part_slot);
extern void sift_heap_probe_flush(SiftHeapProbe *pr);

#endif							/* SIFT_COL_F2_HEAP_PROBE_H */
